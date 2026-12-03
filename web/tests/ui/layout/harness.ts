import { mount, unmount } from 'svelte';
import type { ShellEffect } from '../../../src/api';
import { attachInput, type InputController } from '../../../src/input';
import { createMockApp, type MockApp } from '../../../src/mock';
import { PanelHost, resetUnknownWarnings } from '../../../src/ui';
import type { PanelAnchors } from '../../../src/ui/context';

interface MountConfig {
  panels: Record<string, unknown>;
  anchors?: PanelAnchors | null;
  overlays?: (string | object | null)[];
  effects?: ShellEffect[][];
  touch?: boolean;
  textEditing?: boolean;
  chromePinned?: boolean;
  useInput?: boolean;
  useOnEffects?: boolean;
  uiKeyHandled?: boolean;
}

interface MountedHost {
  refresh(): void;
  setInput(controller: Pick<InputController, 'ui' | 'uiKey'> | null): void;
  setAnchors(next: PanelAnchors | null): void;
  setTextEditing(editing: boolean): void;
  setChromePinned(pinned: boolean | undefined): void;
  focusUi(id: string | null): boolean;
  applyEffects(effects: ShellEffect[]): void;
}

let mounted: MountedHost | null = null;
let input: InputController | null = null;
let mock: MockApp | null = null;
let warnings: string[] = [];
let syncEffectBatches: Array<{ effects: ShellEffect[]; synchronous: boolean }> = [];
let deferredEffectBatches: ShellEffect[][] = [];
let inDispatchTask = false;
let nextUiEffects: ShellEffect[] | null = null;
let nextUiKeyEffects: ShellEffect[] | null = null;

const origWarn = console.warn.bind(console);
console.warn = (...args: unknown[]) => {
  warnings.push(args.map((a) => String(a)).join(' '));
  origWarn(...args);
};

// Track whether effects ran synchronously inside the initiating pointer/click/key task
// (microtasks flush after every individual event listener per HTML spec, so clear on the next macrotask).
for (const evt of ['click', 'keydown', 'pointerdown']) {
  document.addEventListener(
    evt,
    () => {
      inDispatchTask = true;
      setTimeout(() => {
        inDispatchTask = false;
      }, 0);
    },
    true,
  );
}

function cleanup(): void {
  if (input) {
    input.destroy();
    input = null;
  }
  if (mounted) {
    unmount(mounted as unknown as Record<string, unknown>);
    mounted = null;
  }
  mock = null;
}

const origVisualViewport = Object.getOwnPropertyDescriptor(window, 'visualViewport');
let fakeVvListeners: Record<string, Set<EventListener>> = { resize: new Set(), scroll: new Set() };
let fakeVvState: { width: number; height: number; offsetTop: number; offsetLeft: number; scale: number } | null = null;

function installFakeVisualViewport(width: number, height: number, offsetTop = 0, offsetLeft = 0): void {
  fakeVvState = { width, height, offsetTop, offsetLeft, scale: 1 };
  const fake = {
    get width() { return fakeVvState!.width; },
    get height() { return fakeVvState!.height; },
    get offsetTop() { return fakeVvState!.offsetTop; },
    get offsetLeft() { return fakeVvState!.offsetLeft; },
    get scale() { return fakeVvState!.scale; },
    addEventListener(type: string, fn: EventListener) {
      (fakeVvListeners[type] ??= new Set()).add(fn);
    },
    removeEventListener(type: string, fn: EventListener) {
      fakeVvListeners[type]?.delete(fn);
    },
  };
  Object.defineProperty(window, 'visualViewport', {
    configurable: true,
    get: () => fake,
  });
}

function restoreVisualViewport(): void {
  fakeVvState = null;
  fakeVvListeners = { resize: new Set(), scroll: new Set() };
  if (origVisualViewport) {
    Object.defineProperty(window, 'visualViewport', origVisualViewport);
  }
}

const api = {
  mount(cfg: MountConfig) {
    cleanup();
    resetUnknownWarnings();
    warnings = [];
    syncEffectBatches = [];
    deferredEffectBatches = [];

    const root = document.getElementById('app');
    const surface = document.getElementById('canvas-surface');
    if (!root || !surface) throw new Error('missing harness elements');
    root.innerHTML = '';

    const app = createMockApp({
      frames: [],
      panels: cfg.panels as Record<string, string | object>,
      effects: cfg.effects,
      overlays: cfg.overlays,
    });
    app.labels = () => ({
      close: 'Close',
      dismiss: 'Dismiss',
      decrease: 'Decrease',
      increase: 'Increase',
      slideOf: '{current} of {total}',
    });
    const origUi = app.ui.bind(app);
    app.ui = (panel, id, value) => {
      origUi(panel, id, value);
      if (nextUiEffects) {
        const batch = nextUiEffects;
        nextUiEffects = null;
        app.pushEffects(batch);
      }
    };
    const origUiKey = app.uiKey!.bind(app);
    app.uiKey = (panel, id, key, code, mods, text) => {
      origUiKey(panel, id, key, code, mods, text);
      if (nextUiKeyEffects) {
        const batch = nextUiKeyEffects;
        nextUiKeyEffects = null;
        app.pushEffects(batch);
      }
      return Boolean(cfg.uiKeyHandled);
    };
    mock = app;

    const useInput = cfg.useInput ?? true;
    if (useInput) {
      input = attachInput(surface, app, {
        afterInput(effects) {
          syncEffectBatches.push({ effects: effects.slice(), synchronous: inDispatchTask });
          mounted?.applyEffects(effects);
          return effects;
        },
        onEffects(effects) {
          deferredEffectBatches.push(effects.slice());
        },
      });
    }

    const hostProps: Record<string, unknown> = {
      app,
      touch: cfg.touch,
      textEditing: cfg.textEditing ?? false,
      chromePinned: cfg.chromePinned,
    };
    if (useInput && input) {
      hostProps.input = input;
    }
    if (cfg.anchors !== undefined) {
      hostProps.anchors = cfg.anchors;
    }
    if (!useInput && cfg.useOnEffects) {
      hostProps.onEffects = (effects: ShellEffect[]) => {
        syncEffectBatches.push({ effects: effects.slice(), synchronous: inDispatchTask });
      };
    }

    mounted = mount(PanelHost, {
      target: root,
      props: hostProps as Parameters<typeof PanelHost>[1],
    }) as unknown as MountedHost;
  },
  unmount: cleanup,
  setAnchors(next: PanelAnchors | null) {
    mounted?.setAnchors(next);
  },
  setTextEditing(editing: boolean) {
    mounted?.setTextEditing(editing);
  },
  setChromePinned(pinned?: boolean) {
    mounted?.setChromePinned(pinned);
  },
  pushEffects(batch: ShellEffect[]) {
    mock?.pushEffects(batch);
  },
  applyEffects(batch: ShellEffect[]) {
    mounted?.applyEffects(batch);
  },
  emitEffectsOnNextUi(batch: ShellEffect[]) {
    nextUiEffects = batch.slice();
  },
  emitEffectsOnNextUiKey(batch: ShellEffect[]) {
    nextUiKeyEffects = batch.slice();
  },
  refresh() {
    mounted?.refresh();
  },
  getRecords() {
    return mock ? mock.records.slice() : [];
  },
  clearRecords() {
    if (mock) mock.records.length = 0;
  },
  getSyncEffects() {
    return syncEffectBatches.slice();
  },
  getDeferredEffects() {
    return deferredEffectBatches.slice();
  },
  getWarnings() {
    return warnings.slice();
  },
  setSafeAreas(insets: { top?: number; right?: number; bottom?: number; left?: number }) {
    const r = document.documentElement.style;
    if (insets.top !== undefined) r.setProperty('--safe-top', `${insets.top}px`);
    if (insets.right !== undefined) r.setProperty('--safe-right', `${insets.right}px`);
    if (insets.bottom !== undefined) r.setProperty('--safe-bottom', `${insets.bottom}px`);
    if (insets.left !== undefined) r.setProperty('--safe-left', `${insets.left}px`);
  },
  simulateKeyboard(height: number, offsetTop = 0) {
    if (!fakeVvState) {
      installFakeVisualViewport(window.innerWidth, height, offsetTop, 0);
    } else {
      fakeVvState.width = window.innerWidth;
      fakeVvState.height = height;
      fakeVvState.offsetTop = offsetTop;
    }
    for (const fn of fakeVvListeners.resize) fn(new Event('resize'));
    window.dispatchEvent(new Event('resize'));
  },
  restoreKeyboard() {
    restoreVisualViewport();
    window.dispatchEvent(new Event('resize'));
  },
  focusTextSink(text = 'Hello world', start = 0, end = 5) {
    const ta = document.getElementById('text-sink') as HTMLTextAreaElement | null;
    if (!ta) throw new Error('missing #text-sink');
    ta.value = text;
    ta.focus();
    ta.setSelectionRange(start, end);
  },
  getTextSinkState() {
    const ta = document.getElementById('text-sink') as HTMLTextAreaElement | null;
    if (!ta) return { focused: false, start: 0, end: 0 };
    return {
      focused: document.activeElement === ta,
      start: ta.selectionStart,
      end: ta.selectionEnd,
    };
  },
};

(window as unknown as { __mirefLayoutTest: typeof api }).__mirefLayoutTest = api;
