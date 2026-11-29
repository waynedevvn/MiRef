import type { App, ShellEffect } from '../../src/api';
import { attachInput, type InputController } from '../../src/input';
import { createMockApp } from '../../src/mock';

export interface PointerRecord {
  kind: 'down' | 'move' | 'up' | 'cancel' | 'hold';
  id: number;
  x: number;
  y: number;
  button: number;
  mods: number;
  device: 'mouse' | 'touch' | 'pen';
  clicks: number;
  pressure: number;
}

export interface PinchRecord {
  x: number;
  y: number;
  scale: number;
  dx: number;
  dy: number;
}

export interface WheelRecord {
  x: number;
  y: number;
  dx: number;
  dy: number;
  mods: number;
}

export interface KeyRecord {
  key: string;
  code: string;
  mods: number;
  down: boolean;
  handled: boolean;
}

export interface ViewportRecord {
  width: number;
  height: number;
  dpr: number;
}

export interface HarnessState {
  pointers: PointerRecord[];
  pinches: PinchRecord[];
  wheels: WheelRecord[];
  keys: KeyRecord[];
  viewports: ViewportRecord[];
  ticks: number[];
  flushes: number;
  flushReasons: Array<'visibilitychange' | 'pagehide'>;
  framePulls: number;
  effectPulls: number;
  panelPulls: number;
  overlayPulls: number;
  overlays: Array<string | null>;
  framesReceived: number;
  afterInputCalls: ShellEffect[][];
  afterInputProbe: ((effects: ShellEffect[]) => void) | null;
  connectionChecks: Array<'visibilitychange' | 'pageshow'>;
  handledKeys: Set<string>;
  keyDefaultPrevented: Array<{ key: string; down: boolean; defaultPrevented: boolean }>;
  reset(): void;
  wake(): void;
  setHandledKeys(keys: string[]): void;
  pushEffects(batch: ShellEffect[]): void;
  setOverlays(list: Array<string | object | null>): void;
  setAfterInputProbe(fn: ((effects: ShellEffect[]) => void) | null): void;
  callUi(panel: string, id: string, value: unknown): void;
  callUiKey(panel: string, id: string, key: string, code: string, mods: number, text: string): boolean;
  destroy(): void;
  controller: InputController;
}

declare global {
  interface Window {
    __inputHarness?: HarnessState;
  }
}

const canvas = document.getElementById('canvas') as HTMLCanvasElement;
const base = createMockApp();
base.openLink('https://miref.e18.us/b/test#l=1&s=2', 'Guest');

const state: HarnessState = {
  pointers: [],
  pinches: [],
  wheels: [],
  keys: [],
  viewports: [],
  ticks: [],
  flushes: 0,
  flushReasons: [],
  framePulls: 0,
  effectPulls: 0,
  panelPulls: 0,
  overlayPulls: 0,
  overlays: [],
  framesReceived: 0,
  afterInputCalls: [],
  afterInputProbe: null,
  connectionChecks: [],
  handledKeys: new Set<string>(['f', 'Escape', 'ArrowRight']),
  keyDefaultPrevented: [],
  controller: null as unknown as InputController,
  reset() {
    state.pointers.length = 0;
    state.pinches.length = 0;
    state.wheels.length = 0;
    state.keys.length = 0;
    state.viewports.length = 0;
    state.ticks.length = 0;
    state.flushes = 0;
    state.flushReasons.length = 0;
    state.framePulls = 0;
    state.effectPulls = 0;
    state.panelPulls = 0;
    state.overlayPulls = 0;
    state.overlays.length = 0;
    state.framesReceived = 0;
    state.afterInputCalls.length = 0;
    state.afterInputProbe = null;
    state.connectionChecks.length = 0;
    state.keyDefaultPrevented.length = 0;
  },
  wake() {
    state.controller.wake();
  },
  setHandledKeys(keys: string[]) {
    state.handledKeys = new Set(keys);
  },
  pushEffects(batch: ShellEffect[]) {
    base.pushEffects(batch);
  },
  setOverlays(list: Array<string | object | null>) {
    base.setOverlays(list);
  },
  setAfterInputProbe(fn: ((effects: ShellEffect[]) => void) | null) {
    state.afterInputProbe = fn;
  },
  callUi(panel: string, id: string, value: unknown) {
    state.controller.ui(panel, id, value);
  },
  callUiKey(panel: string, id: string, key: string, code: string, mods: number, text: string) {
    return state.controller.uiKey(panel, id, key, code, mods, text);
  },
  destroy() {
    state.controller.destroy();
  },
};

const spyApp: App = {
  ...base, // step-2 members the spy does not count
  openLink: (href, guestName) => base.openLink(href, guestName),
  setViewport(width, height, dpr) {
    state.viewports.push({ width, height, dpr });
    base.setViewport(width, height, dpr);
  },
  tick(nowMs) {
    state.ticks.push(nowMs);
    base.tick(nowMs);
  },
  pointer(kind, id, x, y, button, mods, device, clicks, pressure) {
    state.pointers.push({ kind, id, x, y, button, mods, device, clicks, pressure });
    base.pointer(kind, id, x, y, button, mods, device, clicks, pressure);
  },
  wheel(x, y, dx, dy, mods) {
    state.wheels.push({ x, y, dx, dy, mods });
    base.wheel(x, y, dx, dy, mods);
  },
  pinch(x, y, scale, dx, dy) {
    state.pinches.push({ x, y, scale, dx, dy });
    base.pinch(x, y, scale, dx, dy);
  },
  key(key, code, mods, down) {
    const handled = state.handledKeys.has(key);
    state.keys.push({ key, code, mods, down, handled });
    base.key(key, code, mods, down);
    return handled;
  },
  ui: (panel, id, value) => base.ui(panel, id, value),
  uiKey: (panel, id, key, code, mods, text) => base.uiKey(panel, id, key, code, mods, text),
  takeFrames() {
    state.framePulls += 1;
    return base.takeFrames();
  },
  panels() {
    state.panelPulls += 1;
    return base.panels();
  },
  panel: (name) => base.panel(name),
  overlay() {
    state.overlayPulls += 1;
    return base.overlay();
  },
  flush() {
    state.flushes += 1;
    base.flush();
  },
  takeEffects() {
    state.effectPulls += 1;
    return base.takeEffects();
  },
  themeCss: () => base.themeCss(),
  rasterText: (text, family, size, weight, italic, spacing, scale) =>
    base.rasterText(text, family, size, weight, italic, spacing, scale),
  lodSide: (w, h, scale, previous, dpr, native) =>
    base.lodSide(w, h, scale, previous, dpr, native),
  decodeImage: (bytes, maxSide) => base.decodeImage(bytes, maxSide),
  blobReady: (board, hash) => base.blobReady(board, hash),
  addFont: (ttf) => base.addFont(ttf),
  status: () => base.status(),
};

const controller = attachInput(canvas, spyApp, {
  afterInput(effects) {
    state.afterInputCalls.push(effects);
    state.afterInputProbe?.(effects);
  },
  onFrames(frames) {
    state.framesReceived += frames.length;
  },
  onOverlay(overlayJson) {
    state.overlays.push(overlayJson);
  },
  onPanels() {},
  onConnectionCheck(reason) {
    state.connectionChecks.push(reason);
  },
  onFlush(reason) {
    state.flushReasons.push(reason);
  },
});

// Observe whether keyboard listeners called preventDefault (runs after attachInput's bubble listeners).
window.addEventListener('keydown', (e) => {
  state.keyDefaultPrevented.push({ key: e.key, down: true, defaultPrevented: e.defaultPrevented });
});
window.addEventListener('keyup', (e) => {
  state.keyDefaultPrevented.push({ key: e.key, down: false, defaultPrevented: e.defaultPrevented });
});

state.controller = controller;
window.__inputHarness = state;
