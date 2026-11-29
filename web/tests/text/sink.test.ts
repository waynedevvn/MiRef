import { describe, expect, it } from 'vitest';
import type { ShellEffect } from '../../src/api';
import { createMockApp, type MockApp } from '../../src/mock';
import { TextSink } from '../../src/text';

type Listener = (ev: unknown) => void;

class FakeTarget {
  private listeners = new Map<string, Set<Listener>>();

  addEventListener(type: string, fn: Listener): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(fn);
  }

  removeEventListener(type: string, fn: Listener): void {
    this.listeners.get(type)?.delete(fn);
  }

  count(type: string): number {
    return this.listeners.get(type)?.size ?? 0;
  }

  dispatch(type: string, ev: Record<string, unknown> = {}): { defaultPrevented: boolean } {
    let prevented = false;
    const full = {
      type,
      target: this,
      ...ev,
      get defaultPrevented() {
        return prevented;
      },
      preventDefault() {
        prevented = true;
      },
    };
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(full);
    return full;
  }
}

class FakeStyle {
  [k: string]: unknown;
  setProperty(name: string, value: string) {
    this[name] = value;
  }
}

class FakeElement extends FakeTarget {
  tagName: string;
  style = new FakeStyle();
  attrs = new Map<string, string>();
  parent: FakeElement | null = null;
  children: FakeElement[] = [];
  panel: string | null = null;
  constructor(tag: string) {
    super();
    this.tagName = tag.toUpperCase();
  }
  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
  }
  appendChild(child: FakeElement) {
    child.parent = this;
    this.children.push(child);
    return child;
  }
  remove() {
    if (this.parent) this.parent.children = this.parent.children.filter((c) => c !== this);
    this.parent = null;
  }
  closest(selector: string): FakeElement | null {
    for (let el: FakeElement | null = this; el; el = el.parent) {
      if (el.panel && selector === `[data-panel="${el.panel}"]`) return el;
    }
    return null;
  }
  getBoundingClientRect() {
    return { left: 10, top: 20, width: 800, height: 600 };
  }
}

class FakeTextArea extends FakeElement {
  value = '';
  rows = 0;
  tabIndex = 0;
  selectionStart = 0;
  selectionEnd = 0;
  selectionDirection: 'forward' | 'backward' | 'none' = 'none';
  selectionWrites: Array<[number, number, string]> = [];
  focusCalls = 0;
  constructor(private readonly doc: FakeDocument) {
    super('textarea');
  }
  setSelectionRange(start: number, end: number, dir: 'forward' | 'backward' | 'none' = 'none') {
    this.selectionWrites.push([start, end, dir]);
    this.selectionStart = start;
    this.selectionEnd = end;
    this.selectionDirection = dir;
  }
  focus() {
    this.focusCalls++;
    if (this.doc.activeElement === this) return;
    this.doc.activeElement = this;
    this.dispatch('focus');
  }
  blur(relatedTarget: FakeElement | null = null) {
    if (this.doc.activeElement !== this) return;
    this.doc.activeElement = this.doc.body;
    this.dispatch('blur', { relatedTarget });
  }
  /** What the browser does when the user types: new value and caret, then `input`. */
  type(value: string, caret = value.length, extra: Record<string, unknown> = {}) {
    this.value = value;
    this.selectionStart = caret;
    this.selectionEnd = caret;
    this.dispatch('input', { inputType: 'insertText', isComposing: false, ...extra });
  }
}

class FakeDocument extends FakeTarget {
  body = new FakeElement('body');
  activeElement: FakeElement = this.body;
  focused = true;
  textarea: FakeTextArea | null = null;
  createElement(tag: string) {
    if (tag !== 'textarea') return new FakeElement(tag);
    this.textarea = new FakeTextArea(this);
    return this.textarea;
  }
  hasFocus() {
    return this.focused;
  }
}

class FakeWindow extends FakeTarget {
  innerWidth = 800;
  innerHeight = 600;
  scrollX = 0;
  scrollY = 0;
  scrolls: Array<[number, number]> = [];
  visualViewport = Object.assign(new FakeTarget(), { width: 800, height: 600, offsetLeft: 0, offsetTop: 0, scale: 1 });
  constructor(readonly document: FakeDocument) {
    super();
  }
  scrollTo(x: number, y: number) {
    this.scrolls.push([x, y]);
    this.scrollX = x;
    this.scrollY = y;
  }
}

function setup(caret: [number, number, number, number] | null = [100, 50, 2, 24]) {
  const doc = new FakeDocument();
  const win = new FakeWindow(doc);
  const surface = new FakeElement('canvas');
  const app = createMockApp({ frames: [], panels: {} });
  let drains = 0;
  let caretRect = caret;
  const editingEvents: boolean[] = [];
  const sink = new TextSink(app, {
    win: win as unknown as Window,
    doc: doc as unknown as Document,
    surface: surface as unknown as HTMLElement,
    caretRect: () => caretRect,
    afterCall: () => {
      drains++;
    },
    onEditingChange: (editing) => {
      editingEvents.push(editing);
    },
  });
  const ta = doc.textarea!;
  const textCalls = () =>
    (app as MockApp).records.filter((r) => r.method.startsWith('text')).map((r) => [r.method, ...r.args]);
  return {
    doc,
    win,
    surface,
    app,
    sink,
    ta,
    textCalls,
    editingEvents,
    drains: () => drains,
    setCaret: (r: typeof caret) => {
      caretRect = r;
    },
  };
}

const begin = (text: string, selStart = text.length, selEnd = selStart, id = 'n1'): ShellEffect => ({
  kind: 'beginEdit',
  id,
  text,
  selStart,
  selEnd,
});

describe('TextSink', () => {
  it('creates one transparent 16 px text area that takes no pointer events', () => {
    const { ta, doc } = setup();
    expect(doc.body.children).toEqual([ta]);
    expect(ta.style.fontSize).toBe('16px');
    expect(ta.style.pointerEvents).toBe('none');
    expect(ta.style.opacity).toBe('0');
    expect(ta.style.position).toBe('fixed');
    expect(ta.attrs.has('data-miref-text-sink')).toBe(true);
  });

  it('beginEdit sets value and selection, places at the caret, then focuses', () => {
    const { sink, ta, doc } = setup();
    const rest = sink.handleEffects([begin('hello', 1, 3), { kind: 'title', text: 't' }]);
    expect(rest).toEqual([{ kind: 'title', text: 't' }]);
    expect(sink.editing()).toBe('n1');
    expect(ta.value).toBe('hello');
    expect(doc.activeElement).toBe(ta);
    expect([ta.selectionStart, ta.selectionEnd]).toEqual([1, 3]);
    // Caret (100, 50) inside a surface at (10, 20).
    expect(ta.style.left).toBe('110px');
    expect(ta.style.top).toBe('70px');
    expect(ta.style.height).toBe('24px');
  });

  it('typing: textKey, then textInput with the whole value, then textSelection; no echo of beginEdit', () => {
    const { sink, ta, doc, textCalls, drains } = setup();
    sink.handleEffects([begin('hi')]);
    doc.dispatch('selectionchange'); // async echo of the beginEdit selection
    expect(textCalls()).toEqual([]);

    const kd = ta.dispatch('keydown', { key: 'a', code: 'KeyA', keyCode: 65, isComposing: false });
    expect(kd.defaultPrevented).toBe(false); // the mock does not handle it: native typing goes on
    ta.type('hia');
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([
      ['textKey', 'a', 'KeyA', 0],
      ['textInput', 'hia'],
      ['textSelection', 3, 3],
    ]);
    expect(drains()).toBe(3);
  });

  it('a backward selection goes anchor first; nothing is sent while composing (S3)', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('hello')]);
    doc.dispatch('selectionchange');
    ta.selectionStart = 1;
    ta.selectionEnd = 4;
    ta.selectionDirection = 'backward';
    doc.dispatch('selectionchange');
    // The same range turned forward is a new selection for the core.
    ta.selectionDirection = 'forward';
    doc.dispatch('selectionchange');
    ta.dispatch('compositionstart', { data: '' });
    ta.selectionStart = 2;
    ta.selectionEnd = 2;
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([
      ['textSelection', 4, 1],
      ['textSelection', 1, 4],
    ]);
  });

  it('a key the core handles is prevented; mods are passed', () => {
    const { sink, ta, app, textCalls } = setup();
    sink.handleEffects([begin('hi')]);
    app.textKey = (key: string, code: string, mods: number) => {
      (app as MockApp).records.push({ method: 'textKey', args: [key, code, mods] });
      return key === 'ArrowDown';
    };
    const kd = ta.dispatch('keydown', { key: 'ArrowDown', code: 'ArrowDown', keyCode: 40, shiftKey: true });
    expect(kd.defaultPrevented).toBe(true);
    expect(textCalls()).toEqual([['textKey', 'ArrowDown', 'ArrowDown', 1]]);
  });

  it('composition: every composing value and the final one reach textInput, no textKey in between', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('')]);
    ta.dispatch('compositionstart', { data: '' });
    ta.dispatch('keydown', { key: 'Process', code: 'KeyT', keyCode: 229, isComposing: true });
    ta.type('t', 1, { isComposing: true, inputType: 'insertCompositionText' });
    ta.dispatch('keydown', { key: 'i', code: 'KeyI', keyCode: 229, isComposing: true });
    ta.type('ti', 2, { isComposing: true, inputType: 'insertCompositionText' });
    ta.dispatch('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, isComposing: true });
    // The core moves the caret while composing: not written (it would cancel the composition).
    const writes = ta.selectionWrites.length;
    sink.handleEffects([{ kind: 'textSelection', start: 0, end: 0 }]);
    expect(ta.selectionWrites.length).toBe(writes);
    ta.type('tiế', 3, { isComposing: true, inputType: 'insertCompositionText' });
    ta.dispatch('compositionend', { data: 'tiế' }); // value already sent: no duplicate
    // Safari: the Enter that accepted the candidate arrives after compositionend with keyCode 229.
    ta.dispatch('keydown', { key: 'Enter', code: 'Enter', keyCode: 229, isComposing: false });
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([
      ['textInput', 't'],
      ['textInput', 'ti'],
      ['textInput', 'tiế'],
      ['textSelection', 3, 3],
    ]);
  });

  it('compositionend sends the final value when no input followed', () => {
    const { sink, ta, textCalls } = setup();
    sink.handleEffects([begin('')]);
    ta.dispatch('compositionstart', { data: '' });
    ta.type('nihon', 5, { isComposing: true });
    ta.value = '日本';
    ta.dispatch('compositionend', { data: '日本' });
    expect(textCalls()).toEqual([
      ['textInput', 'nihon'],
      ['textInput', '日本'],
    ]);
  });

  it('a selection set by the core is written to the text area without echoing back', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('one\ntwo', 1)]);
    sink.handleEffects([{ kind: 'textSelection', start: 5, end: 5 }]);
    expect([ta.selectionStart, ta.selectionEnd]).toEqual([5, 5]);
    doc.dispatch('selectionchange');
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([]);
    // A backward range (anchor after focus) keeps its direction for native Shift+Arrow.
    sink.handleEffects([{ kind: 'textSelection', start: 6, end: 2 }]);
    expect(ta.selectionWrites.at(-1)).toEqual([2, 6, 'backward']);
    // A user move afterwards is sent.
    ta.selectionStart = ta.selectionEnd = 0;
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([['textSelection', 0, 0]]);
  });

  it('UTF-16 offsets go through untouched (astral characters count 2)', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('🎨', 2)]);
    ta.type('🎨a', 3);
    doc.dispatch('selectionchange');
    expect(textCalls()).toEqual([
      ['textInput', '🎨a'],
      ['textSelection', 3, 3],
    ]);
  });

  it('blur ends the edit with one textBlur; later blurs and events send nothing', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('x')]);
    ta.blur();
    expect(sink.editing()).toBe(null);
    ta.dispatch('blur', { relatedTarget: null });
    ta.type('xy');
    doc.dispatch('selectionchange');
    ta.dispatch('keydown', { key: 'a', code: 'KeyA', keyCode: 65 });
    expect(textCalls()).toEqual([['textBlur']]);
  });

  it('endEdit from the core blurs without calling textBlur', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('x')]);
    sink.handleEffects([{ kind: 'endEdit' }]);
    expect(sink.editing()).toBe(null);
    expect(doc.activeElement).toBe(doc.body);
    ta.dispatch('blur', { relatedTarget: null });
    expect(textCalls()).toEqual([]);
  });

  it('endEdit then beginEdit in one batch keeps the focus (phone keyboard stays up)', () => {
    const { sink, ta, doc, textCalls } = setup();
    sink.handleEffects([begin('one')]);
    sink.handleEffects([{ kind: 'endEdit' }, begin('two', 0, 0, 'n2')]);
    expect(sink.editing()).toBe('n2');
    expect(doc.activeElement).toBe(ta);
    expect(ta.value).toBe('two');
    expect(textCalls()).toEqual([]);
  });

  it('a blur toward the selection bar keeps editing and the next click focuses again (finding 12)', () => {
    const { sink, ta, doc, win, textCalls } = setup();
    sink.handleEffects([begin('x')]);
    const bar = new FakeElement('div');
    bar.panel = 'selection';
    const bold = bar.appendChild(new FakeElement('button'));
    ta.blur(bold);
    expect(sink.editing()).toBe('n1');
    expect(textCalls()).toEqual([]);
    win.dispatch('click');
    expect(doc.activeElement).toBe(ta);
  });

  it('a blur because the window lost focus keeps editing', () => {
    const { sink, ta, doc, win, textCalls } = setup();
    sink.handleEffects([begin('x')]);
    doc.focused = false;
    ta.blur();
    expect(sink.editing()).toBe('n1');
    doc.focused = true;
    win.dispatch('focus');
    expect(doc.activeElement).toBe(ta);
    expect(textCalls()).toEqual([]);
  });

  it('pointerup refocuses if not focused, and once more on touch after beginEdit', () => {
    const { sink, ta, doc, win } = setup();
    sink.handleEffects([begin('x')]);
    const calls = ta.focusCalls;
    win.dispatch('pointerup', { pointerType: 'mouse' });
    expect(ta.focusCalls).toBe(calls); // focused already
    win.dispatch('pointerup', { pointerType: 'touch' });
    expect(ta.focusCalls).toBe(calls + 1); // iOS: confirm inside the touch end
    win.dispatch('touchend');
    expect(ta.focusCalls).toBe(calls + 1);
    doc.activeElement = doc.body;
    win.dispatch('pointerup', { pointerType: 'touch' });
    expect(doc.activeElement).toBe(ta);
  });

  it('cancels the surface mousedown only while editing', () => {
    const { sink, surface } = setup();
    expect(surface.dispatch('mousedown').defaultPrevented).toBe(false);
    sink.handleEffects([begin('x')]);
    expect(surface.dispatch('mousedown').defaultPrevented).toBe(true);
    sink.handleEffects([{ kind: 'endEdit' }]);
    expect(surface.dispatch('mousedown').defaultPrevented).toBe(false);
  });

  it('stays inside the visual viewport and undoes page scroll', () => {
    const { sink, ta, win, setCaret } = setup();
    sink.handleEffects([begin('x')]);
    // The keyboard shrinks the visual viewport; the caret is now under it.
    win.visualViewport.height = 300;
    setCaret([100, 500, 2, 24]);
    win.scrollY = 40;
    win.visualViewport.dispatch('resize');
    expect(win.scrolls).toEqual([[0, 0]]);
    expect(ta.style.top).toBe(`${300 - 24 - 4}px`);
    // Before the overlay has a caret, the text area waits at the last pointerdown.
    sink.handleEffects([{ kind: 'endEdit' }]);
    setCaret(null);
    win.dispatch('pointerdown', { clientX: 200, clientY: 120 });
    sink.handleEffects([begin('y')]);
    expect([ta.style.left, ta.style.top]).toEqual(['200px', '120px']);
  });

  it('a call made while a batch is applied drains once, after the batch', () => {
    const { sink, ta, doc, drains, textCalls } = setup();
    sink.handleEffects([begin('x')]);
    const before = drains();
    // Focusing for a beginEdit can blur-and-refocus synchronously in some engines; simulate an input inside it.
    const focus = ta.focus.bind(ta);
    ta.focus = () => {
      focus();
      ta.type('xy');
      ta.type('xyz');
    };
    doc.activeElement = doc.body; // focus left silently: the next beginEdit focuses again
    sink.handleEffects([begin('x', 0, 0, 'n2')]);
    expect(drains()).toBe(before + 1);
    expect(textCalls()).toEqual([['textInput', 'xy'], ['textInput', 'xyz']]);
  });

  it('notifies onEditingChange on begin, end, blur and destroy without flickering across note switches', () => {
    const { sink, ta, doc, editingEvents } = setup();
    expect(editingEvents).toEqual([]);
    sink.handleEffects([begin('a', 1, 1, 'n1')]);
    expect(editingEvents).toEqual([true]);

    // Switching directly to another note in the same batch must not emit false -> true.
    sink.handleEffects([{ kind: 'endEdit' }, begin('b', 1, 1, 'n2')]);
    expect(editingEvents).toEqual([true]);

    // Window losing focus does not end editing.
    doc.focused = false;
    ta.blur();
    expect(editingEvents).toEqual([true]);
    doc.focused = true;
    ta.focus();

    // Real blur (e.g. iOS keyboard done) ends editing.
    ta.blur();
    expect(editingEvents).toEqual([true, false]);

    // Core-driven begin then endEdit.
    sink.handleEffects([begin('c', 1, 1, 'n3')]);
    sink.handleEffects([{ kind: 'endEdit' }]);
    expect(editingEvents).toEqual([true, false, true, false]);

    // Destroy while editing emits false once.
    sink.handleEffects([begin('d', 1, 1, 'n4')]);
    sink.destroy();
    expect(editingEvents).toEqual([true, false, true, false, true, false]);
  });

  it('destroy removes the text area and every listener', () => {
    const { sink, ta, doc, win, surface } = setup();
    sink.destroy();
    expect(doc.body.children).toEqual([]);
    expect(ta.count('input') + doc.count('selectionchange') + win.count('pointerup') + surface.count('mousedown')).toBe(0);
  });
});
