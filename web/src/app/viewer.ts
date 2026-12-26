// The web app: loads the core, starts it with the stored key and files, and mounts the canvas (W7), the overlay
// (E16), the panels (W8, E11) and input (W9, E12) around it; when the core shows its editor panels, the text sink
// (E13) and media in (E15) join (./edit.ts). States come from App.status() and the core's own panels; this file
// adds no text.
// Pixi compiles shaders and uniform sync with `new Function` unless this is loaded; the /b/ CSP has no unsafe-eval.
import 'pixi.js/unsafe-eval';
import { makeSmallCopies } from './small';
import { mount } from 'svelte';
import type { App, ShellEffect, StartOptions } from '../api';
import { FramePlayer, blobStoreSource } from '../canvas';
import { attachInput, type InputController } from '../input';
import { OverlayLayer } from '../overlay';
import { openPlatform, type Platform } from '../platform';
import { PanelHost } from '../ui';
import type { PanelAnchors } from '../ui/context';
import { createEditing, isEditing, mediaLimits } from './edit';
import { assetBase, bootCard, DEFAULT_NAME, type BootCard } from './boot';
import { IDENTITY_EDIT } from '../canvas/edit-output';
import { workerEditSource } from '../canvas/svg';
import { createMediaWorkerPool } from '../media';
import { createKeptFetcher } from '../media/keptFetcher';
import { downloadBlob, type OutputSources } from './clipboard';
import { portable } from '../canvas/kyomi';
import { createEffects } from './effects';
import { scheduleCanvasFonts } from './fonts';
import { coreFiles, createHost, NAME_FILE, readyBlob } from './host';
import { loadCore } from './wasm';

export interface Viewer {
  app: App;
  player: FramePlayer;
  input: InputController;
  root: HTMLElement;
  platform: Platform;
  rtcDiagnostics(): RtcDiagnostics | null;
}

export interface RtcDiagnostics {
  paths: Record<string, string>;
  statsAvailable: boolean;
  sentBytes?: number;
  recvBytes?: number;
}

export function osName(ua = navigator.userAgent): StartOptions['platform'] {
  if (/Mac|iPhone|iPad|iPod/.test(ua)) return 'mac';
  if (/Win/.test(ua)) return 'windows';
  return 'linux';
}

export function isTouch(): boolean {
  return (typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches) || navigator.maxTouchPoints > 0;
}

async function guestName(platform: Platform, card: BootCard | null): Promise<string> {
  const saved = platform.files.get(NAME_FILE);
  if (saved) {
    const name = new TextDecoder().decode(saved).trim();
    if (name) return name;
  }
  if (!card) return DEFAULT_NAME;
  const name = (await card.askName(DEFAULT_NAME)) || DEFAULT_NAME;
  platform.files.write(NAME_FILE, new TextEncoder().encode(name));
  return name;
}

function el(cls: string, parent?: HTMLElement): HTMLDivElement {
  const d = document.createElement('div');
  d.className = cls;
  parent?.appendChild(d);
  return d;
}

export async function startViewer(): Promise<Viewer | null> {
  const card = bootCard();
  const base = assetBase(card);
  const size = card?.size ?? 0;
  const corePromise = loadCore(true, size > 0 ? (bytes) => card?.progress?.(Math.min(1, bytes / size)) : undefined); // download and streaming compile run while storage opens and the name is asked
  try {
    const platform = await openPlatform();
    const [name, nodeKey, core] = await Promise.all([
      card?.askGuestName === false ? '' : guestName(platform, card),
      platform.keys.loadOrCreate(),
      corePromise,
    ]);
    const viewer = await mountViewer(platform, core.start.bind(core), core.module, nodeKey, name, base);
    card?.hide();
    return viewer;
  } catch (e) {
    console.error('miref: the viewer could not start', e);
    document.querySelector('.miref-viewer')?.remove();
    card?.fail();
    return null;
  }
}

export async function mountViewer(
  platform: Platform,
  start: (host: ReturnType<typeof createHost>, options: StartOptions) => App,
  wasmModule: WebAssembly.Module | null,
  nodeKey: Uint8Array,
  name: string,
  base: string,
  /** A page that embeds MiRef opens its own items instead of the address bar's link (`../embed`). */
  embed?: (app: App) => void,
): Promise<Viewer> {
  const root = el('miref-viewer');
  root.dataset.state = 'idle';
  root.dataset.painted = 'false';
  const surface = el('miref-canvas', root);
  el('miref-banner', root).setAttribute('aria-hidden', 'true');
  el('miref-spinner', root).setAttribute('aria-hidden', 'true');
  const panelsEl = el('miref-panels-root', root);
  document.body.appendChild(root);

  let input: InputController | null = null;
  let player: FramePlayer | null = null;
  let app: App | null = null;
  let wokeEarly = false;
  const wake = () => { if (input) input.wake(); else wokeEarly = true; };

  // A phone keeps this to the page: another copy of the core's memory can cost it the tab.
  const kept = wasmModule && !platform.phone && typeof Worker !== 'undefined' ? createKeptFetcher(wasmModule) : null;

  const host = createHost(platform, {
    wake,
    fetchKept: kept ? (blob) => kept.fetch(blob) : undefined,
    blobStored(board, hash) {
      if (app) readyBlob(app, board, hash);
      player?.blobReady(hash);
      wake();
    },
    progress(hash, f) { player?.setProgress(hash, f); },
    blobAdded(_board, hash) {
      player?.blobReady(hash);
      wake();
    },
  });

  const touch = isTouch();
  app = start(host, {
    nodeKey,
    files: coreFiles(platform),
    locales: [...(navigator.languages?.length ? navigator.languages : [navigator.language || 'en'])],
    platform: osName(),
    touch,
    limits: mediaLimits(platform.phone),
  });
  const core = app;

  player = await FramePlayer.create({
    host: surface,
    app: core,
    assets: {
      ...blobStoreSource(platform.blobs, embed ? () => '' : host.board),
      smallFile: (hash) => core.smallFile?.(hash),
      smallLook: (hash) => core.smallLook?.(hash) ?? null,
    },
    phone: platform.phone,
  });
  const frames = player;

  const overlay = new OverlayLayer({ host: surface, cursorTarget: surface });

  const panels = mount(PanelHost, {
    target: panelsEl,
    props: { app: core, touch, iconBase: `${base}icons/` },
  }) as {
    refresh(names?: string[]): void;
    setInput(c: InputController | null): void;
    setAnchors(a: PanelAnchors | null): void;
    setTextEditing(editing: boolean): void;
    applyEffects(e: ShellEffect[]): void;
  };

  const updateStatus = () => {
    const s = core.status();
    if (root.dataset.state !== s.state) root.dataset.state = s.state;
    root.dataset.peers = String(s.peers);
  };

  const loadBoardFonts = scheduleCanvasFonts(base, core, () => {
    frames.fontsChanged();
    wake();
  });

  const firstPaint = () => {
    if (root.dataset.painted === 'true' || frames.stats().nodes === 0) return;
    root.dataset.painted = 'true';
    loadBoardFonts();
  };

  // Per-image outputs read originals from the blob store (asking the core for missing ones) and render edits in an
  // edit-only worker (no second wasm instance); SVG sources are rasterized here first (workers cannot decode SVG).
  platform.blobs.requestBlob = (board, hash) => { core.requestBlob?.(board, hash); wake(); };
  window.addEventListener('pagehide', () => platform.blobs.dispose());
  const editPool = createMediaWorkerPool({ count: 1, noWasm: true });
  const workerSource = workerEditSource;
  const outputs: OutputSources = {
    has: (board, hash) => platform.blobs.has(board, hash),
    read: (board, hash, mime) => platform.blobs.readOriginal(board, hash, { type: mime }),
    portable,
    edit: async (source, item) => editPool.edit(await workerSource(source, item.mime), item.edit ?? IDENTITY_EDIT),
    toPng: async (source, mime) => editPool.edit(await workerSource(source, mime), IDENTITY_EDIT),
    render: (req) => frames.renderSelectionPng(req),
    download: (name, blob) => downloadBlob(name, blob),
    failed: (count, total) => {
      if (total === undefined && count === 0) return;
      core.fileFailed('image-output', total === undefined ? String(count) : `${count}/${total}`);
      wake();
    },
    copiedAsPng: () => { core.fileFailed('image-output', 'png'); wake(); },
  };
  const effects = createEffects(root, core, wake, (req) => frames.renderSelectionPng(req), outputs);
  const reconnect = () => {
    core.reconnect();
    core.tick(Date.now());
    wake();
  };
  const editing = createEditing({
    app: core,
    platform,
    surface,
    touch,
    wasmModule,
    board: host.board,
    caretRect: () => overlay.caretRect(),
    wake,
    input: () => input,
    onTextEditingChange: (on) => {
      panels.setTextEditing(on);
      input?.syncViewport();
    },
  });

  // Every effect, whether drained inside an input handler (focus, file picker, clipboard need the gesture) or
  // pulled on the next frame, goes through here to its owner (plan review finding 11).
  const dispatch = (batch: ShellEffect[]) => {
    const rest = editing.handleEffects(batch);
    for (const e of rest) {
      if (e.kind === 'makeSmall') {
        void makeSmallCopies(core, e.board, e.assets, {
          read: (board, hash) => platform.blobs.read(board, hash),
          make: kept && ((source) => kept.makeSmall(source)),
          store: async (board, hash, bytes) => { host.blobPut(board, hash, bytes); await platform.blobs.settled(); },
        }).then(wake);
      }
    }
    if (rest.some((e) => e.kind === 'focusUi')) panels.applyEffects(rest);
    effects.run(rest);
    for (const m of rest) if (m.kind === 'media') frames.mediaEffect(m);
  };

  let anchorKey = '';
  const applyOverlay = (json: string | null) => {
    const o = overlay.apply(json);
    const a: PanelAnchors | null = o
      ? { selectionBox: o.selectionBox, topLabelLift: o.topLabelLift, selectionEditKey: o.selectionEditKey,
          contextMenuAt: o.contextMenuAt }
      : null;
    const key = JSON.stringify(a);
    if (key !== anchorKey) { anchorKey = key; panels.setAnchors(a); }
    editing.update();
  };

  const onPanels = (names: string[]) => {
    editing.setEditing(isEditing(names));
    panels.refresh(names);
    updateStatus();
  };

  input = attachInput(surface, core, {
    maxDpr: platform.phone ? 2 : 3,
    onFrames: (f) => { frames.apply(f); firstPaint(); },
    onOverlay: applyOverlay,
    onEffects: dispatch,
    afterInput: (e) => { dispatch(e); },
    onPanels,
    onConnectionCheck: reconnect,
    onFlush: () => { editing.syncPins(); },
  });
  panels.setInput(input);
  window.addEventListener('online', reconnect);
  platform.files.flushOnHide();
  setInterval(() => { updateStatus(); editing.syncPins(); }, 1000);

  // Full-screen layer on iPhone follows the visual viewport (the toolbar comes and goes).
  const vv = window.visualViewport;
  const fit = () => root.style.setProperty('--miref-vvh', `${Math.round(vv?.height ?? window.innerHeight)}px`);
  fit();
  vv?.addEventListener('resize', fit);

  // The whole href goes to the core, which parses it (spec 5); TS never reads the fragment.
  if (embed) embed(core);
  else core.openLink(document.URL, name);
  if (wokeEarly) input.wake();
  input.wake();
  updateStatus();
  const debugCore = core as App & { rtcDiagnostics?: () => RtcDiagnostics | null };
  return { app: core, player: frames, input, root, platform, rtcDiagnostics: () => debugCore.rtcDiagnostics?.() ?? null };
}
