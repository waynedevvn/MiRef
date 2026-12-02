import type { ShellEffect } from '../../src/api';
import { decode } from '../../src/canvas/decode.worker';
import { imageSize } from '../../src/canvas/image-size';
import { attachInput, type InputController } from '../../src/input';
import { attachMediaIn, createMediaWorkerPool, type MediaInController } from '../../src/media';
import { createMockApp, type MockApp } from '../../src/mock';
import { BlobStore, openDb } from '../../src/platform';
import { IDENTITY_EDIT } from '../../src/canvas/edit-output';
import { workerEditSource } from '../../src/canvas/svg';

export interface MediaHarness {
  ready: Promise<void>;
  app: MockApp;
  input: InputController;
  media: MediaInController;
  blobs: BlobStore;
  boardId: string;
  clickEvents: Array<{ inSameTask: boolean; accept: string; multiple: boolean }>;
  reset(): void;
  pushEffects(batch: ShellEffect[]): void;
  callUiAndCheckPickerSync(panel: string, id: string, value: unknown): {
    clickedDuringUi: boolean;
    accept: string;
    multiple: boolean;
  };
  checkOrientationFixture(url: string): Promise<{
    headerDims: [number, number] | null;
    bitmapW: number;
    bitmapH: number;
    leftPixel: [number, number, number, number];
    rightPixel: [number, number, number, number];
  }>;
  makePngFile(name: string, width: number, height: number, fill: string): Promise<File>;
  makeLargeJpegFile(name: string, width: number, height: number): Promise<File>;
  dispatchDropFiles(files: File[], x?: number, y?: number): void;
  /** Dispatches a paste of `file`; true when a listener took it (media-in calls preventDefault synchronously). */
  dispatchPasteFile(file: File, target?: EventTarget): boolean;
  reconfigureTouch(touch: boolean): void;
  /** The viewer's per-image output path for an SVG: main-thread raster, edit-only worker PNG. */
  svgOutputPng(svg: string): Promise<{ type: string; width: number; height: number; left: number[]; right: number[] }>;
}

declare global {
  interface Window {
    __mediaHarness?: MediaHarness;
  }
}

const canvas = document.getElementById('canvas') as HTMLCanvasElement;
const app = createMockApp();
app.openLink('https://miref.e18.us/b/media-test#l=1&s=2', 'Guest');

const boardId = 'media-harness-board';
let inUiTask = false;
const clickEvents: Array<{ inSameTask: boolean; accept: string; multiple: boolean }> = [];
let media!: MediaInController;
let input!: InputController;
let blobs!: BlobStore;
// The mock build has no wasm `prepareMedia`: opt in to the test-only SHA-256 stand-in (S2).
const pool = createMediaWorkerPool({ phone: false, fallbackHash: true });

function spyFileInputClick(controller: MediaInController) {
  const el = controller.fileInput;
  if (!el) return;
  const orig = el.click.bind(el);
  el.click = () => {
    clickEvents.push({
      inSameTask: inUiTask,
      accept: el.accept,
      multiple: el.multiple,
    });
    // Avoid opening native OS file dialog in headless tests while still recording the exact sync click.
    void orig;
  };
}

function mountControllers(touch: boolean) {
  media?.destroy();
  input?.destroy();
  media = attachMediaIn({
    app,
    surface: canvas,
    board: () => boardId,
    blobs,
    pool,
    touch,
    phone: touch,
    onWake: () => input?.wake(),
  });
  spyFileInputClick(media);
  input = attachInput(canvas, app, {
    afterInput: (effects) => media.handleEffects(effects),
  });
}

const ready = (async () => {
  const db = await openDb();
  blobs = await BlobStore.load(db, { phone: false });
  mountControllers(false);
})();

const harness: MediaHarness = {
  ready,
  app,
  get input() {
    return input;
  },
  get media() {
    return media;
  },
  get blobs() {
    return blobs;
  },
  boardId,
  clickEvents,
  reset() {
    app.records.length = 0;
    app.calls.length = 0;
    clickEvents.length = 0;
  },
  pushEffects(batch) {
    app.pushEffects(batch);
  },
  callUiAndCheckPickerSync(panel, id, value) {
    const before = clickEvents.length;
    inUiTask = true;
    try {
      input.ui(panel, id, value);
    } finally {
      inUiTask = false;
    }
    const added = clickEvents.slice(before);
    const last = added[added.length - 1];
    return {
      clickedDuringUi: Boolean(last?.inSameTask),
      accept: last?.accept ?? '',
      multiple: Boolean(last?.multiple),
    };
  },
  async checkOrientationFixture(url: string) {
    const res = await fetch(url);
    const blob = await res.blob();
    const headerDims = await imageSize(blob);
    const decoded = await decode({
      id: 1,
      blob,
      side: 256,
      aspect: headerDims ? headerDims[0] / headerDims[1] : 1,
      nearest: false,
      gray: false,
      encode: false,
    });
    const bm = decoded.bitmap!;
    const c = document.createElement('canvas');
    c.width = bm.width;
    c.height = bm.height;
    const ctx = c.getContext('2d')!;
    ctx.drawImage(bm, 0, 0);
    const left = ctx.getImageData(Math.floor(bm.width * 0.25), Math.floor(bm.height * 0.5), 1, 1).data;
    const right = ctx.getImageData(Math.floor(bm.width * 0.75), Math.floor(bm.height * 0.5), 1, 1).data;
    const out = {
      headerDims,
      bitmapW: bm.width,
      bitmapH: bm.height,
      leftPixel: [left[0], left[1], left[2], left[3]] as [number, number, number, number],
      rightPixel: [right[0], right[1], right[2], right[3]] as [number, number, number, number],
    };
    bm.close();
    return out;
  },
  async makePngFile(name: string, width: number, height: number, fill: string) {
    const c = document.createElement('canvas');
    c.width = width;
    c.height = height;
    const ctx = c.getContext('2d')!;
    ctx.fillStyle = fill;
    ctx.fillRect(0, 0, width, height);
    const blob = await new Promise<Blob>((res) => c.toBlob((b) => res(b!), 'image/png'));
    return new File([blob], name, { type: 'image/png' });
  },
  async makeLargeJpegFile(name: string, width: number, height: number) {
    // Build a textured 12 MP (4000x3000) JPEG offscreen before the test starts measuring long tasks.
    const c = new OffscreenCanvas(width, height);
    const ctx = c.getContext('2d')!;
    const grad = ctx.createLinearGradient(0, 0, width, height);
    grad.addColorStop(0, '#c0392b');
    grad.addColorStop(0.5, '#2980b9');
    grad.addColorStop(1, '#27ae60');
    ctx.fillStyle = grad;
    ctx.fillRect(0, 0, width, height);
    for (let i = 0; i < 64; i++) {
      ctx.fillStyle = i % 2 === 0 ? '#f1c40f' : '#8e44ad';
      ctx.fillRect((i * 61) % width, (i * 47) % height, 180, 120);
    }
    const blob = await c.convertToBlob({ type: 'image/jpeg', quality: 0.9 });
    return new File([blob], name, { type: 'image/jpeg' });
  },
  dispatchDropFiles(files: File[], x = 200, y = 160) {
    const dt = new DataTransfer();
    for (const f of files) dt.items.add(f);
    window.dispatchEvent(new DragEvent('dragenter', { dataTransfer: dt, bubbles: true, cancelable: true }));
    window.dispatchEvent(
      new DragEvent('drop', {
        dataTransfer: dt,
        clientX: x,
        clientY: y,
        bubbles: true,
        cancelable: true,
      }),
    );
  },
  dispatchPasteFile(file: File, target: EventTarget = window) {
    const dt = new DataTransfer();
    dt.items.add(file);
    const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
    return !target.dispatchEvent(ev);
  },
  reconfigureTouch(touch: boolean) {
    mountControllers(touch);
  },
  async svgOutputPng(svg: string) {
    const editPool = createMediaWorkerPool({ count: 1, noWasm: true });
    try {
      const source = new Blob([svg], { type: 'image/svg+xml' });
      const png = await editPool.edit(await workerEditSource(source, 'image/svg+xml'), IDENTITY_EDIT);
      const bm = await createImageBitmap(png);
      const c = new OffscreenCanvas(bm.width, bm.height);
      const ctx = c.getContext('2d')!;
      ctx.drawImage(bm, 0, 0);
      const px = (x: number) => Array.from(ctx.getImageData(x, Math.floor(bm.height / 2), 1, 1).data);
      const out = { type: png.type, width: bm.width, height: bm.height, left: px(5), right: px(bm.width - 5) };
      bm.close();
      return out;
    } finally {
      editPool.destroy();
    }
  },
};

window.__mediaHarness = harness;
