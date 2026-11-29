// Playwright harness for the text sink: the recording mock plays a tiny core (double tap on the note begins an
// edit, a tap outside ends it, ArrowDown moves the caret to the end, Escape ends) so E12 input + E16 overlay +
// the sink run together as in the app.
import type { ShellEffect } from '../../src/api';
import { attachInput } from '../../src/input';
import { createMockApp } from '../../src/mock';
import { OverlayLayer } from '../../src/overlay';
import { TextSink } from '../../src/text';

const NOTE = { x: 40, y: 200, w: 300, h: 120 };

interface Log {
  calls: Array<[string, ...unknown[]]>;
  text: string;
  editing: boolean;
  /** `window.event.type` while `afterInput` ran: the DOM event whose handler applied the effects. */
  afterInputEvents: string[];
}

const log: Log = { calls: [], text: 'hello', editing: false, afterInputEvents: [] };
const canvas = document.getElementById('canvas') as HTMLCanvasElement;
const stage = document.getElementById('stage') as HTMLElement;
const app = createMockApp({ frames: [], panels: {} });
let sel: [number, number] = [5, 5];

const inNote = (x: number, y: number) => x >= NOTE.x && x <= NOTE.x + NOTE.w && y >= NOTE.y && y <= NOTE.y + NOTE.h;

const basePointer = app.pointer.bind(app);
app.pointer = (kind, id, x, y, button, mods, device, clicks, pressure) => {
  basePointer(kind, id, x, y, button, mods, device, clicks, pressure);
  log.calls.push(['pointer', kind, clicks, device]);
  if (kind !== 'down') return;
  if (inNote(x, y) && clicks >= 2 && !log.editing) {
    log.editing = true;
    sel = [log.text.length, log.text.length];
    app.pushEffects([{ kind: 'beginEdit', id: 'n1', text: log.text, selStart: sel[0], selEnd: sel[1] }]);
  } else if (!inNote(x, y) && log.editing) {
    log.editing = false;
    app.pushEffects([{ kind: 'endEdit' }]);
  }
};
app.textInput = (value: string) => {
  log.calls.push(['textInput', value]);
  log.text = value;
};
app.textSelection = (start: number, end: number) => {
  log.calls.push(['textSelection', start, end]);
  sel = [start, end];
};
app.textKey = (key: string, code: string, mods: number) => {
  log.calls.push(['textKey', key, code, mods]);
  if (key === 'ArrowDown') {
    sel = [log.text.length, log.text.length];
    app.pushEffects([{ kind: 'textSelection', start: sel[0], end: sel[1] }]);
    return true;
  }
  if (key === 'Escape') {
    log.editing = false;
    app.pushEffects([{ kind: 'endEdit' }]);
    return true;
  }
  return false;
};
app.textBlur = () => {
  log.calls.push(['textBlur']);
  log.editing = false;
};
app.ui = (panel, id, value) => {
  log.calls.push(['ui', panel, id, value]);
};
app.overlay = () => {
  if (!log.editing) return null;
  const col = Math.min(sel[1], 30);
  return JSON.stringify({
    cursor: 'text',
    selectionBox: null,
    topLabelLift: 0,
    contextMenuAt: null,
    parts: [{ kind: 'caret', key: 'caret', rect: [NOTE.x + 8 + col * 9, NOTE.y + 8, 2, 22], color: '#2f6feb', collapsed: true }],
  });
};

const overlay = new OverlayLayer({ host: stage, cursorTarget: canvas });
let sink: TextSink | null = null;

const input = attachInput(canvas, app, {
  afterInput: (effects: ShellEffect[]) => {
    log.afterInputEvents.push((window as unknown as { event?: Event }).event?.type ?? 'none');
    return sink?.handleEffects(effects);
  },
  onOverlay: (json) => {
    overlay.apply(json);
    sink?.update();
  },
});
sink = new TextSink(app, {
  surface: canvas,
  caretRect: () => overlay.caretRect(),
  afterCall: () => input.drainEffects(),
});

document.getElementById('bold')!.addEventListener('pointerdown', (e) => e.preventDefault());
document.getElementById('bold')!.addEventListener('mousedown', (e) => e.preventDefault());
document.getElementById('bold')!.addEventListener('click', () => input.ui('selection', 'sel:bold', null));

declare global {
  interface Window {
    __text: { log: Log; sink: TextSink; textarea: HTMLTextAreaElement };
  }
}
window.__text = { log, sink, textarea: sink.el };
