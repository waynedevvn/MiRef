// Loads the core: the wasm built by scripts/build_web.sh (web/src/wasm), or the mock when it is not built.
// The module is compiled here (streaming) and kept: the media worker instantiates the same compiled module
// instead of downloading and compiling the wasm again (spec 6.5, plan review finding 13c).
import type { App, Host, PrepareMedia, StartOptions } from '../api';

interface WasmModule {
  default: (input?: unknown) => Promise<unknown>;
  start: (host: Host, options: StartOptions) => App;
  installLocaleCatalog?: (locale: string, json: string) => void;
  prepareMedia?: PrepareMedia;
}

// Globs so the build works with and without the generated module.
const modules = import.meta.glob<WasmModule>('../wasm/miref_web.js');
const wasmUrls = import.meta.glob<string>('../wasm/miref_web_bg.wasm', { query: '?url', import: 'default' });

export interface Core {
  real: boolean;
  /** The compiled core, to post to workers; null with the mock. */
  module: WebAssembly.Module | null;
  start(host: Host, options: StartOptions): App;
  prepareMedia?: PrepareMedia;
  /** Hands the core one language's words (builds with `external-locales`). */
  installLocale?: (locale: string, json: string) => void;
}

/** Reads a copy of the download only to count it: the original response keeps the browser's cache of compiled code. */
async function count(res: Response, onBytes: (bytes: number) => void): Promise<void> {
  try {
    const reader = res.clone().body?.getReader();
    if (!reader) return;
    for (let bytes = 0; ;) {
      const { done, value } = await reader.read();
      if (done) return;
      onBytes(bytes += value.byteLength);
    }
  } catch { /* the compile reports a broken download */ }
}

/** Compiles while the bytes stream in; falls back to a whole download when the server's type is not wasm. */
async function compile(url: string, onBytes?: (bytes: number) => void): Promise<WebAssembly.Module> {
  if (typeof WebAssembly.compileStreaming === 'function') {
    try {
      const res = await fetch(url);
      if (onBytes) void count(res, onBytes);
      return await WebAssembly.compileStreaming(res);
    } catch (e) {
      console.warn('miref: streaming compile failed, compiling the whole file', e);
    }
  }
  const res = await fetch(url);
  return WebAssembly.compile(await res.arrayBuffer());
}

/** Starts the download and streaming compile at once; resolves when the module is ready. */
export async function loadCore(allLocales = true, onBytes?: (bytes: number) => void): Promise<Core> {
  const load = Object.values(modules)[0];
  if (!load) {
    console.warn('miref: no wasm build, using the mock app');
    const { createMockApp } = await import('../mock'); // only in builds without the wasm
    return { real: false, module: null, start: () => createMockApp() };
  }
  const url = Object.values(wasmUrls)[0];
  const wasmModule = load();
  const [mod, compiled, catalogs] = await Promise.all([
    wasmModule,
    url ? url().then((u) => compile(u, onBytes)) : null,
    wasmModule.then((mod) => allLocales && mod.installLocaleCatalog ? import('./localeCatalogs') : undefined),
  ]);
  // When a compiled module is unavailable, wasm-bindgen streams the file next to the JS module.
  await mod.default(compiled ? { module_or_path: compiled } : undefined);
  if (catalogs && mod.installLocaleCatalog) {
    catalogs.installLocaleCatalogs(mod.installLocaleCatalog);
  }
  return { real: true, module: compiled, start: (host, options) => mod.start(host, options), prepareMedia: mod.prepareMedia, installLocale: mod.installLocaleCatalog };
}
