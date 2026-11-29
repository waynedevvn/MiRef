// Canvas fonts, loaded after the first paint: the core shapes and rasters text with them (App.addFont), and the
// panels get the same faces through the FontFace API.
import type { App } from '../api';

const UI_FONT_FALLBACK_MS = 4000;

const FONTS: { file: string; family: string; weight: string }[] = [
  { file: 'PlusJakartaSans-Regular.ttf', family: 'Plus Jakarta Sans', weight: '400' },
  { file: 'PlusJakartaSans-Medium.ttf', family: 'Plus Jakarta Sans', weight: '500' },
  { file: 'PlusJakartaSans-SemiBold.ttf', family: 'Plus Jakarta Sans', weight: '600' },
  { file: 'PlusJakartaSans-Bold.ttf', family: 'Plus Jakarta Sans', weight: '700' },
  { file: 'IBMPlexMono-Regular.ttf', family: 'IBM Plex Mono', weight: '400' },
  { file: 'IBMPlexMono-Medium.ttf', family: 'IBM Plex Mono', weight: '500' },
];

async function fontBytes(base: string, file: string): Promise<Uint8Array<ArrayBuffer> | null> {
  try {
    const res = await fetch(`${base}fonts/${file}`);
    // A dev server answers a missing file with its index page.
    if (!res.ok || (res.headers.get('content-type') ?? '').includes('text/html')) return null;
    return new Uint8Array(await res.arrayBuffer());
  } catch {
    return null;
  }
}

function registerFont(app: Pick<App, 'addFont'>, file: string, bytes: Uint8Array): boolean {
  try {
    app.addFont(bytes);
    return true;
  } catch (e) {
    console.warn('miref: addFont failed', file, e);
    return false;
  }
}

async function loadFonts(base: string, app: Pick<App, 'addFont'>): Promise<boolean> {
  const got = await Promise.all(FONTS.map(async (f) => {
    const bytes = await fontBytes(base, f.file);
    return bytes && { f, bytes };
  }));
  let added = false;
  for (const g of got) {
    if (!g) continue;
    if (registerFont(app, g.f.file, g.bytes)) added = true;
    if (typeof FontFace !== 'undefined' && document.fonts) {
      try {
        const face = new FontFace(g.f.family, g.bytes, { weight: g.f.weight, display: 'swap' });
        document.fonts.add(await face.load());
      } catch { /* the panels keep the system font */ }
    }
  }
  return added;
}

/** Start the UI fallback timer and return the hook for the first board paint. */
export function scheduleCanvasFonts(base: string, app: Pick<App, 'addFont'>, onAdded: () => void): () => void {
  let uiAsked = false;
  const askUi = () => {
    if (uiAsked) return;
    uiAsked = true;
    void loadFonts(base, app).then((added) => {
      if (added) onAdded();
    });
  };
  const uiTimer = setTimeout(askUi, UI_FONT_FALLBACK_MS);

  let painted = false;
  return () => {
    if (painted) return;
    painted = true;
    clearTimeout(uiTimer);
    requestAnimationFrame(() => setTimeout(() => {
      askUi();
      const emoji = 'NotoColorEmoji.ttf';
      void fontBytes(base, emoji).then((bytes) => {
        if (bytes && registerFont(app, emoji, bytes)) onAdded();
      });
    }, 0));
  };
}
