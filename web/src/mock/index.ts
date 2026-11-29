import type { App, ShellEffect } from '../api';
import frameB64 from './fixtures/frame-0.b64?raw';
import panelsJson from './fixtures/panels.json?raw';

export interface MockFixtures {
  /** Canvas frames (docs/native-canvas.md), delivered once by the first `takeFrames()` after a viewport is set. */
  frames: Uint8Array[];
  /** Panel name -> ui::Node JSON (text or object). */
  panels: Record<string, string | object>;
  /** Scripted shell effects: each `takeEffects()` returns the next batch (then `[]`). */
  effects?: ShellEffect[][];
  /** Scripted `overlay()` results: each call returns the next entry, the last one repeats. */
  overlays?: (string | object | null)[];
}

export type MockApp = App & {
  calls: string[];
  /** Every call with its raw arguments, in order. */
  records: { method: string; args: unknown[] }[];
  /** Queue a batch of effects for the next `takeEffects()`. */
  pushEffects(batch: ShellEffect[]): void;
  /** Replace the overlay script. */
  setOverlays(list: (string | object | null)[]): void;
};

export function decodeBase64(text: string): Uint8Array {
  const bin = atob(text.trim());
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export function recordedFixtures(): MockFixtures {
  return { frames: [decodeBase64(frameB64)], panels: JSON.parse(panelsJson) };
}

/** An `App` that replays recorded frames and panel JSON. No wasm, no network. */
export function createMockApp(fixtures: MockFixtures = recordedFixtures()): MockApp {
  const calls: string[] = [];
  const records: { method: string; args: unknown[] }[] = [];
  const rec = (method: string, ...args: unknown[]) => { records.push({ method, args }); };
  const effects: ShellEffect[][] = (fixtures.effects ?? []).map((b) => b.slice());
  let overlays = fixtures.overlays ?? [];
  let overlayAt = 0;
  let unsent = false;
  let uploads: string[] = [];
  const panels: Record<string, string> = {};
  for (const [k, v] of Object.entries(fixtures.panels)) panels[k] = typeof v === 'string' ? v : JSON.stringify(v);
  let pending: Uint8Array[] = [];
  let state: ReturnType<App['status']>['state'] = 'idle';
  const log = (s: string) => { calls.push(s); };
  return {
    calls,
    records,
    pushEffects(batch) { effects.push(batch.slice()); },
    setOverlays(list) { overlays = list; overlayAt = 0; },
    openLink(href, guestName) { rec('openLink', href, guestName); log(`openLink ${href} ${guestName}`); state = 'live'; pending = fixtures.frames.slice(); },
    setViewport(w, h, dpr) { rec('setViewport', w, h, dpr); log(`setViewport ${w}x${h}@${dpr}`); pending = fixtures.frames.slice(); },
    tick() {},
    sendNow() { return 0; },
    pointer(kind, id, ...rest) { rec('pointer', kind, id, ...rest); log(`pointer ${kind} ${id}`); },
    wheel(...a) { rec('wheel', ...a); log('wheel'); },
    pinch(...a) { rec('pinch', ...a); log('pinch'); },
    key(key, ...rest) { rec('key', key, ...rest); log(`key ${key}`); return false; },
    ui(panel, id, value) { rec('ui', panel, id, value); log(`ui ${panel}/${id}`); },
    takeFrames() { const out = pending; pending = []; return out; },
    panels() { return Object.keys(panels); },
    panel(name) { return panels[name] ?? null; },
    takeEffects(): ShellEffect[] { return effects.shift() ?? []; },
    themeCss() { return ':root{--bg:#f3f5f8;--fg:#1b2330;--accent:#2f5fd0}'; },
    rasterText() { return null; },
    sharpText() { return false; },
    glyphFrame() {},
    glyphRun() { return null; },
    glyphDropNode() {},
    glyphClearNodes() {},
    glyphUploads() { return []; },
    glyphEpoch() { return 0; },
    glyphReset() {},
    glyphStats() { return { glyphs: 0, pages: 0, bitmapPages: 0, plain: 0, evicted: 0, pageSize: 1024, range: 8, guard: 0.125, weightBias: 0.016 }; },
    lodSide(w, h, scale, _previous, dpr) { return Math.ceil(Math.max(w, h) * scale * dpr); },
    decodeImage() { return null; },
    labels() { return {}; }, // every label comes from the core; the mock has none
    blobReady(...a) { rec('blobReady', ...a); },
    mediaProgress(id, playing, ...rest) { rec('mediaProgress', id, playing, ...rest); log(`mediaProgress ${id} ${playing}`); },
    uiKey(...a) { rec('uiKey', ...a); log(`uiKey ${a[0]}/${a[1]} ${a[2]}`); return false; },
    textInput(...a) { rec('textInput', ...a); log('textInput'); },
    textSelection(...a) { rec('textSelection', ...a); log(`textSelection ${a[0]}-${a[1]}`); },
    textKey(...a) { rec('textKey', ...a); log(`textKey ${a[0]}`); return false; },
    textBlur() { rec('textBlur'); log('textBlur'); },
    dragFiles(over) { rec('dragFiles', over); log(`dragFiles ${over}`); },
    drop(payload) { rec('drop', payload); log('drop'); unsent = true; },
    file(purpose, name, bytes) { rec('file', purpose, name, bytes); log(`file ${purpose} ${name}`); unsent = true; },
    fileFailed(purpose, message) { rec('fileFailed', purpose, message); log(`fileFailed ${purpose}`); },
    accepts(name, size) { rec('accepts', name, size); return null; },
    primeMedia(hash, dhash) { rec('primeMedia', hash, dhash); log(`primeMedia ${hash}`); },
    overlay() {
      rec('overlay');
      if (!overlays.length) return null;
      const v = overlays[Math.min(overlayAt++, overlays.length - 1)];
      return v === null || typeof v === 'string' ? v : JSON.stringify(v);
    },
    flush() { rec('flush'); log('flush'); unsent = false; uploads = []; },
    pending() { return { unsent, uploads }; },
    addFont() {},
    reconnect() {},
    status() { return { state, peers: state === 'live' ? 1 : 0 }; },
  };
}
