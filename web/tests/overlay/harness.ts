import '../../src/styles/tokens.css';
import { OverlayLayer, type Overlay, type RectPart } from '../../src/overlay';
import { createFrameLoop } from '../../src/input/loop';
import { createMockApp } from '../../src/mock';

interface BenchResult {
  frames: number;
  ghosts: number;
  maxMs: number;
  p95Ms: number;
  avgMs: number;
  samples: number[];
  reusedAll: boolean;
}

interface OverlayHarness {
  readonly layer: OverlayLayer;
  readonly canvas: HTMLDivElement;
  apply(input: string | Overlay | null): Overlay | null;
  loadFixture(name: string): Promise<Overlay | null>;
  cursor(): string;
  getCanvasClicks(): number;
  resetCanvasClicks(): void;
  captureNodeRefs(): void;
  checkReused(keys: string[]): { reused: number; total: number; missing: string[] };
  benchGhosts(frames?: number, ghostCount?: number): Promise<BenchResult>;
  runMockFrameSync(overlay: Overlay): Promise<{ sameFrame: boolean; frameCount: number; overlayParts: number }>;
}

const stage = document.getElementById('stage') as HTMLDivElement;
const canvas = document.getElementById('canvas') as HTMLDivElement;
const layer = new OverlayLayer({ host: stage, cursorTarget: canvas });

let canvasClicks = 0;
canvas.addEventListener('pointerdown', () => {
  canvasClicks += 1;
});

let savedRefs = new Map<string, Element>();

function makeGhostOverlay(step: number, ghostCount: number): Overlay {
  const dx = step * 3.5;
  const dy = step * 1.75;
  const parts: Overlay['parts'] = [
    {
      kind: 'rect',
      key: 'drag-active',
      rect: [38.5 + dx, 48.5 + dy, 223, 143],
      stroke: '#7c9cff',
      strokeWidth: 1.5,
      radius: 4,
      dashed: false,
    },
  ];
  for (let i = 0; i < ghostCount; i++) {
    const col = i % 8;
    const row = Math.floor(i / 8);
    const ghost: RectPart = {
      kind: 'rect',
      key: `drag-ghost-${i}`,
      rect: [20 + col * 42 + dx, 30 + row * 34 + dy, 36, 28],
      fill: 'rgba(246, 235, 218, 0.02)',
      stroke: 'rgba(246, 235, 218, 0.2)',
      strokeWidth: 1,
      radius: 4,
      dashed: true,
    };
    parts.push(ghost);
  }
  parts.push(
    {
      kind: 'line',
      key: 'drag-guide-v',
      from: [40 + dx, 72],
      to: [40 + dx, 620],
      color: 'rgba(124, 156, 255, 0.561)',
      width: 1,
      dashed: false,
    },
    {
      kind: 'label',
      key: 'drag-hud',
      at: [150 + dx, 200 + dy],
      anchor: 'topCenter',
      style: 'hud',
      text: `X ${Math.round(40 + dx)}  Y ${Math.round(50 + dy)}`,
      secondary: 'Snap 24 px',
      bg: 'rgba(28, 25, 22, 0.941)',
      border: 'rgba(124, 156, 255, 0.341)',
      color: '#f6f1e9',
      opacity: 1,
    },
  );
  return {
    cursor: 'grabbing',
    selectionBox: [40 + dx, 50 + dy, 220, 140],
    topLabelLift: 0,
    contextMenuAt: null,
    parts,
  };
}

const nextFrame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve));

const harness: OverlayHarness = {
  layer,
  canvas,
  apply(input) {
    return layer.apply(input);
  },
  async loadFixture(name) {
    const res = await fetch(`/tests/fixtures/overlay/${name}.json`);
    if (!res.ok) throw new Error(`failed to fetch overlay fixture ${name}: ${res.status}`);
    const text = await res.text();
    return layer.apply(text);
  },
  cursor() {
    return canvas.style.cursor;
  },
  getCanvasClicks() {
    return canvasClicks;
  },
  resetCanvasClicks() {
    canvasClicks = 0;
  },
  captureNodeRefs() {
    savedRefs = new Map();
    for (const el of layer.root.querySelectorAll('[data-overlay-key]')) {
      const key = el.getAttribute('data-overlay-key');
      if (key) savedRefs.set(key, el);
    }
  },
  checkReused(keys) {
    let reused = 0;
    const missing: string[] = [];
    for (const key of keys) {
      const prev = savedRefs.get(key);
      const curr = layer.root.querySelector(`[data-overlay-key="${CSS.escape(key)}"]`);
      if (!curr) {
        missing.push(key);
      } else if (prev && prev === curr) {
        reused += 1;
      }
    }
    return { reused, total: keys.length, missing };
  },
  async benchGhosts(frames = 60, ghostCount = 64) {
    // Pre-build realistic JSON payloads (matching what App.overlay() returns per frame).
    const payloads: string[] = [];
    for (let i = 0; i <= frames; i++) {
      payloads.push(JSON.stringify(makeGhostOverlay(i, ghostCount)));
    }
    // Warmup frame mounts the 64 ghost nodes and settles JIT/layout.
    layer.apply(payloads[0]);
    const initialEls = new Map<string, Element>();
    for (let i = 0; i < ghostCount; i++) {
      const key = `drag-ghost-${i}`;
      const el = layer.root.querySelector(`[data-overlay-key="${key}"]`);
      if (el) initialEls.set(key, el);
    }
    await nextFrame();
    await nextFrame();

    const samples: number[] = [];
    for (let f = 1; f <= frames; f++) {
      await nextFrame();
      const t0 = performance.now();
      layer.apply(payloads[f]);
      samples.push(performance.now() - t0);
    }

    let reusedAll = initialEls.size === ghostCount;
    for (const [key, prev] of initialEls) {
      const curr = layer.root.querySelector(`[data-overlay-key="${key}"]`);
      if (curr !== prev) reusedAll = false;
    }

    const sorted = [...samples].sort((a, b) => a - b);
    const maxMs = sorted[sorted.length - 1] ?? 0;
    const p95Ms = sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))] ?? 0;
    const avgMs = samples.reduce((a, b) => a + b, 0) / Math.max(1, samples.length);
    return { frames, ghosts: ghostCount, maxMs, p95Ms, avgMs, samples, reusedAll };
  },
  async runMockFrameSync(overlay) {
    const mock = createMockApp({
      frames: [new Uint8Array([1, 2, 3])],
      panels: {},
      overlays: [overlay],
    });
    mock.setViewport(1280, 800, 2);

    let frameTick = -1;
    let overlayTick = -1;
    let tick = 0;
    let frameCount = 0;
    let overlayParts = 0;

    return new Promise((resolve) => {
      const loop = createFrameLoop(mock, {
        autoStart: false,
        onFrames(frames) {
          tick += 1;
          frameTick = tick;
          frameCount = frames.length;
        },
        onOverlay(json) {
          overlayTick = tick;
          const applied = layer.apply(json);
          overlayParts = applied?.parts.length ?? 0;
          loop.destroy();
          resolve({
            sameFrame: frameTick === overlayTick && frameTick > 0,
            frameCount,
            overlayParts,
          });
        },
      });
      loop.wake();
    });
  },
};

declare global {
  interface Window {
    __overlay?: OverlayHarness;
  }
}

window.__overlay = harness;
