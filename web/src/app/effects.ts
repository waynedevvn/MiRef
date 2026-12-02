// Shell effects from the core: open a URL, copy, full screen, screen wake lock, title, downloads.
import type { App, PngRender, ShellEffect } from '../api';
import {
  copyOutput, downloadBlob, downloadFile, downloadFiles, downloadOutputs, type OutputSources, writeRichClipboard,
} from './clipboard';
import { extractMediaFrame } from '../canvas/media';
import { setMediaCpuPct } from '../media/workerPool';

type FsDoc = Document & { webkitFullscreenElement?: Element | null; webkitExitFullscreen?: () => void };
type FsEl = HTMLElement & { webkitRequestFullscreen?: () => void };

export interface EffectRunner {
  run(effects: ShellEffect[]): void;
  destroy(): void;
}

/**
 * `root` is the viewer element. Where the Fullscreen API is missing (iPhone Safari) the viewer becomes a layer
 * over the whole visual viewport instead (`data-fullscreen="layer"`).
 */
export function createEffects(
  root: HTMLElement,
  app: Pick<App, 'key'> & Partial<Pick<App, 'framePng'>>,
  onChange: () => void,
  renderPng?: (req: PngRender) => Promise<Blob | null>,
  outputs?: OutputSources,
): EffectRunner {
  const doc = document as FsDoc;
  let wantFullscreen = false;
  let wantWake = false;
  let lock: WakeLockSentinel | null = null;

  const fsElement = () => doc.fullscreenElement ?? doc.webkitFullscreenElement ?? null;

  const layer = (on: boolean) => {
    if (on) root.dataset.fullscreen = 'layer';
    else delete root.dataset.fullscreen;
  };

  const fullscreen = (on: boolean) => {
    wantFullscreen = on;
    const el = document.documentElement as FsEl;
    if (on) {
      if (fsElement()) return;
      if (el.requestFullscreen && document.fullscreenEnabled) {
        el.requestFullscreen({ navigationUI: 'hide' }).then(() => layer(false), () => layer(true));
      } else if (el.webkitRequestFullscreen) {
        try { el.webkitRequestFullscreen(); } catch { layer(true); }
      } else {
        layer(true);
      }
    } else {
      layer(false);
      if (!fsElement()) return;
      if (document.exitFullscreen) document.exitFullscreen().catch(() => {});
      else doc.webkitExitFullscreen?.();
    }
  };

  // The browser left full screen on its own (Esc is not delivered to the page then): close the core's view too.
  const onFsChange = () => {
    if (!fsElement() && wantFullscreen && root.dataset.fullscreen !== 'layer') {
      wantFullscreen = false;
      app.key('Escape', 'Escape', 0, true);
      app.key('Escape', 'Escape', 0, false);
      onChange();
    }
  };

  const wake = async (on: boolean) => {
    wantWake = on;
    if (!on) {
      const l = lock;
      lock = null;
      await l?.release().catch(() => {});
      return;
    }
    if (lock || !('wakeLock' in navigator) || document.visibilityState !== 'visible') return;
    try {
      const l = await navigator.wakeLock.request('screen');
      if (!wantWake) { void l.release(); return; }
      lock = l;
      l.addEventListener('release', () => { if (lock === l) lock = null; });
    } catch { /* not allowed now (battery saver, not visible) */ }
  };

  // The browser drops the lock when the page is hidden; take it again when it comes back.
  const onVisible = () => { if (document.visibilityState === 'visible' && wantWake && !lock) void wake(true); };

  document.addEventListener('fullscreenchange', onFsChange);
  document.addEventListener('webkitfullscreenchange', onFsChange);
  document.addEventListener('visibilitychange', onVisible);

  return {
    run(effects) {
      for (const e of effects) {
        switch (e.kind) {
          case 'openUrl':
            if (/^(https?:|mailto:)/i.test(e.url)) window.open(e.url, '_blank', 'noopener,noreferrer');
            break;
          case 'copy':
            void navigator.clipboard?.writeText(e.text).catch(() => {});
            break;
          case 'copyRich': {
            const pending = e.render && renderPng ? renderPng(e.render).catch(() => null) : Promise.resolve(null);
            void pending.then((png) => writeRichClipboard(e.text, png)).catch(() => {});
            break;
          }
          case 'copyImage':
            void writeRichClipboard('', e.png).catch(() => {});
            break;
          case 'renderPng':
            if (renderPng) {
              void renderPng(e.render).then((blob) => { if (blob) downloadBlob(e.name, blob); }).catch(() => {});
            }
            break;
          case 'imageOutputs':
            if (!outputs || e.items.length === 0) break;
            if (e.target === 'clipboard') {
              // Started now, inside the gesture: the item's image entries are promises.
              void copyOutput(e.text, e.items[0], e.fallback, outputs).catch(() => {});
            } else {
              void downloadOutputs(e.items, outputs).catch(() => {});
            }
            break;
          case 'download':
            downloadFile(e.name, e.bytes);
            break;
          case 'downloadFiles':
            downloadFiles(e.files);
            break;
          case 'extractFrame': {
            // The current GIF/WebP/video frame as a PNG; empty bytes tell the core it failed (it shows the error).
            const { id, asset, dragOut } = e;
            const frame = asset ? extractMediaFrame(id, asset).catch(() => null) : Promise.resolve(null);
            void frame
              .then((blob) => blob?.arrayBuffer() ?? new ArrayBuffer(0))
              .then((buf) => { app.framePng?.(id, new Uint8Array(buf), dragOut); onChange(); });
            break;
          }
          case 'configurePerf':
            setMediaCpuPct(e.cpuPct);
            break;
          case 'fullscreen':
            fullscreen(e.on);
            break;
          case 'wakeLock':
            void wake(e.on);
            break;
          case 'title':
            document.title = e.text;
            break;
        }
      }
    },
    destroy() {
      document.removeEventListener('fullscreenchange', onFsChange);
      document.removeEventListener('webkitfullscreenchange', onFsChange);
      document.removeEventListener('visibilitychange', onVisible);
      void wake(false);
    },
  };
}
