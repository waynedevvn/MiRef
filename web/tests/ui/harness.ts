import { mount, unmount } from 'svelte';
import type { App, ShellEffect } from '../../src/api';
import { createMockApp } from '../../src/mock';
import { PanelHost, resetUnknownWarnings } from '../../src/ui';

interface UiCall {
  panel: string;
  id: string;
  value: unknown;
}

interface MountOpts {
  touch?: boolean;
  themeCss?: string;
}

let mounted: Record<string, unknown> | null = null;
let calls: UiCall[] = [];
let warnings: string[] = [];
let canvasPointerDowns = 0;

const origWarn = console.warn.bind(console);
console.warn = (...args: unknown[]) => {
  warnings.push(args.map((a) => String(a)).join(' '));
  origWarn(...args);
};

const underlay = document.getElementById('canvas-underlay');
underlay?.addEventListener('pointerdown', () => {
  canvasPointerDowns += 1;
});

function createPanelApp(panels: Record<string, unknown>, themeCss: string): App {
  const serialized: Record<string, string> = {};
  for (const [k, v] of Object.entries(panels)) {
    serialized[k] = typeof v === 'string' ? v : JSON.stringify(v);
  }
  return {
    ...createMockApp({ frames: [], panels: {} }), // step-2 members the panel tests do not use
    openLink() {},
    setViewport() {},
    tick() {},
    pointer() {},
    wheel() {},
    pinch() {},
    key() { return false; },
    ui(panel: string, id: string, value: unknown) {
      calls.push({ panel, id, value });
    },
    takeFrames() { return []; },
    panels() { return Object.keys(serialized); },
    panel(name: string) { return serialized[name] ?? null; },
    takeEffects(): ShellEffect[] { return []; },
    themeCss() { return themeCss; },
    rasterText() { return null; },
    lodSide(w, h, scale, _prev, dpr) { return Math.ceil(Math.max(w, h) * scale * dpr); },
    decodeImage() { return null; },
    labels() { return { close: 'Close', dismiss: 'Dismiss', decrease: 'Decrease', increase: 'Increase', slideOf: '{current} of {total}' }; },
    blobReady() {},
    addFont() {},
    status() { return { state: 'live', peers: 1 }; },
  };
}

const api = {
  mountPanels(panels: Record<string, unknown>, opts: MountOpts = {}) {
    if (mounted) {
      unmount(mounted);
      mounted = null;
    }
    resetUnknownWarnings();
    calls = [];
    warnings = [];
    canvasPointerDowns = 0;
    const root = document.getElementById('app');
    if (!root) throw new Error('missing #app');
    root.innerHTML = '';
    const css = opts.themeCss ?? ':root { --accent: #7c9cff; --island-solid: #23201d; }';
    const app = createPanelApp(panels, css);
    mounted = mount(PanelHost, {
      target: root,
      props: { app, touch: opts.touch, iconBase: '/icons/' },
    });
  },
  unmount() {
    if (mounted) {
      unmount(mounted);
      mounted = null;
    }
  },
  getCalls() {
    return calls.slice();
  },
  clearCalls() {
    calls = [];
  },
  getWarnings() {
    return warnings.slice();
  },
  clearWarnings() {
    warnings = [];
  },
  getCanvasPointerDowns() {
    return canvasPointerDowns;
  },
  setSafeAreas(insets: { top?: number; right?: number; bottom?: number; left?: number }) {
    const r = document.documentElement.style;
    if (insets.top !== undefined) r.setProperty('--safe-top', `${insets.top}px`);
    if (insets.right !== undefined) r.setProperty('--safe-right', `${insets.right}px`);
    if (insets.bottom !== undefined) r.setProperty('--safe-bottom', `${insets.bottom}px`);
    if (insets.left !== undefined) r.setProperty('--safe-left', `${insets.left}px`);
  },
};

(window as unknown as { __mirefUiTest: typeof api }).__mirefUiTest = api;
