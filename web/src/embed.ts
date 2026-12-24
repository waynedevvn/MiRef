// MiRef inside another app's page: `embed.html` in a same-origin frame. The page waits for `frame.contentWindow
// .mirefEmbed` (a promise), opens its items, and reads them back to save. MiRef keeps nothing: no link, no sync, no
// library; images live in the browser's blob cache while the board is open.
import './app/app.css';
import type { App } from './api';
import { mountViewer } from './app/viewer';
import { loadCore } from './app/wasm';
import { openPlatform } from './platform';

export interface EmbedImage { hash: string; name: string; mime: string; width: number; height: number; data: string }
export interface EmbedPayload {
  items: Record<string, unknown>[];
  groups?: Record<string, { name?: string; parent?: string | null }>;
  images?: EmbedImage[];
}
export interface EmbedBoard extends EmbedPayload {
  /** Every visible item as an SVG `<g>`, by id; images as `href="asset:<hash>"`. */
  svg: Record<string, string>;
}
export interface MirefEmbed {
  open(board: EmbedPayload, editable: boolean): void;
  /** Centred at a point of the frame in CSS pixels, or in the middle of the view. */
  insert(board: EmbedPayload, x?: number, y?: number): void;
  /** Centred at a point of the board. */
  insertAt(board: EmbedPayload, x: number, y: number): void;
  patch(changes: { id: string; fields?: Record<string, unknown>; delete?: boolean }[]): void;
  read(): Promise<EmbedBoard>;
  /** The board now, without the images' bytes. */
  board(): EmbedBoard;
  /** The hash and size MiRef knows an image by; null when it is not an image it can show. */
  image(name: string, bytes: Uint8Array): EmbedImage | null;
  selection(): string[];
  /** Counts up with every change. */
  revision(): number;
  set(key: string, value: string): void;
  fit(): void;
}
declare global { interface Window { mirefEmbed?: Promise<MirefEmbed> } }

type EmbedApp = App & Required<Pick<App,
  'embedOpen' | 'embedInsert' | 'embedPatch' | 'embedSet' | 'embedExport' | 'embedSelection' | 'embedRevision'>>;

function base64(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i += 0x8000) out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(out);
}

/** The core's payload: image bytes by hash and their catalogue entries. */
function payload(board: EmbedPayload): string {
  const assets: Record<string, unknown> = {}, originals: Record<string, string> = {};
  for (const m of board.images ?? []) {
    originals[m.hash] = m.data;
    assets[m.hash] = { id: m.hash, name: m.name, mime: m.mime, size: Math.floor((m.data.length * 3) / 4), width: m.width,
                       height: m.height, storage: 'native' };
  }
  return JSON.stringify({ items: board.items, groups: board.groups ?? {}, assets, originals });
}

// One chunk per language, fetched when the page asks for it (English is in the core).
const LOCALES = import.meta.glob<string>('../../crates/ref-core/locales/*.json', { query: '?raw', import: 'default' });

async function start(): Promise<MirefEmbed> {
  const core = loadCore(false);
  const platform = await openPlatform();
  const [loaded, nodeKey] = await Promise.all([core, platform.keys.loadOrCreate()]);
  let app!: EmbedApp;
  const viewer = await mountViewer(platform, loaded.start.bind(loaded), loaded.module, nodeKey, '', new URL('./', document.baseURI).href,
    (a) => { app = a as EmbedApp; app.embedOpen('{}', false); });
  viewer.root.dataset.embed = '';
  const wake = () => viewer.input.wake();
  const exported = () => JSON.parse(app.embedExport()) as { items: Record<string, unknown>[]; groups: EmbedBoard['groups'];
    svg: EmbedBoard['svg']; assets: Record<string, { name: string; mime: string; width: number; height: number }> };
  return {
    open(board, editable) { app.embedOpen(payload(board), editable); wake(); },
    insert(board, x, y) { app.embedInsert(payload(board), x, y); wake(); },
    insertAt(board, x, y) { app.embedInsert(payload(board), x, y, true); wake(); },
    patch(changes) { app.embedPatch(JSON.stringify(changes)); wake(); },
    board() { const { assets: _, ...board } = exported(); return board; },
    async read() {
      app.flush();
      const out = exported();
      const images: EmbedImage[] = [];
      for (const hash of new Set(out.items.map((i) => i.asset).filter((h): h is string => typeof h === 'string'))) {
        const a = out.assets[hash];
        const blob = await platform.blobs.readOriginal('', hash, { type: a?.mime }).catch(() => null);
        if (!a || !blob) throw new Error(`miref: image ${hash.slice(0, 8)} is not here`);
        images.push({ hash, name: a.name, mime: a.mime, width: a.width, height: a.height, data: base64(new Uint8Array(await blob.arrayBuffer())) });
      }
      return { items: out.items, groups: out.groups, svg: out.svg, images };
    },
    image(name, bytes) {
      const m = loaded.prepareMedia?.(bytes);
      return m && m.mime.startsWith('image/') ? { hash: m.hash, name, mime: m.mime, width: m.width, height: m.height, data: base64(bytes) } : null;
    },
    selection: () => app.embedSelection(),
    revision: () => app.embedRevision(),
    set(key, value) {
      const words = key === 'language' ? LOCALES[`../../crates/ref-core/locales/${value}.json`] : undefined;
      const apply = () => { app.embedSet(key, value); wake(); };
      if (words) void words().then((json) => loaded.installLocale?.(value, json)).then(apply, apply); else apply();
    },
    fit() { viewer.input.ui('camera', 'camera:fit', null); wake(); },
  };
}

window.mirefEmbed = start();
