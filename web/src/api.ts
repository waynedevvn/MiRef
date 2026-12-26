// The wasm surface, frozen for step 1 (web viewer design, section 7).
// Shape is fixed; names may be adjusted by the builder.

export interface Host {                       // TS side, given to wasm at start
  now(): number;
  storeWrite(name: string, bytes: Uint8Array | null): void;      // null removes; written behind
  blobHas(board: string, hash: string): boolean;                 // from an in-memory index
  blobOpen(board: string, hash: string, total: number): number;  // sink id
  blobWrite(sink: number, chunk: Uint8Array): boolean | void;   // false (or a throw): chunk lost, the download fails
  blobClose(sink: number, ok: boolean): void;
  /** The core stored a blob (step 2): the store already has the bytes when the media worker wrote them. */
  blobPut(board: string, hash: string, bytes: Uint8Array): void;
  blobRead(board: string, hash: string, offset: number, length: number): Promise<Uint8Array | null>;
  blobSize(board: string, hash: string): number | null;               // total bytes, for serving a blob in chunks
  /**
   * Fetches a kept blob from `url` in a worker, opens it with `key` and `id`, checks `hash` and stores it. Resolves with
   * its size. Rejects with 'expired' (ask for a new address), 'large' (over `max` or the worker's own limit) or 'failed'.
   */
  blobFetch?(board: string, hash: string, url: string, key: Uint8Array, id: Uint8Array, max: number): Promise<number>;
  /** Ends once an original that is not here yet arrived, or did not come in time. */
  blobNeed?(board: string, hash: string): Promise<unknown>;
  wake(): void;                                                  // state changed: schedule a frame
}

export interface StartOptions {
  nodeKey: Uint8Array;                 // 32 bytes
  files: Map<string, Uint8Array>;      // snapshot of the core store
  locales: string[];
  platform: 'mac' | 'windows' | 'linux';   // for shortcut labels
  touch: boolean;
  /** Override the browser OAuth client ID compiled into WASM. */
  googleClientId?: string;
  /** Media limits by device class (spec 6.5). */
  limits: { maxFileBytes: number; maxFiles: number; maxPixels: number };
}

export interface App {
  openLink(href: string, guestName: string): void;
  authCallback?(hash: string): boolean;
  authCancelled?(): void;
  setViewport(
    width: number,
    height: number,
    dpr: number,
    visibleX?: number,
    visibleY?: number,
    visibleW?: number,
    visibleH?: number,
  ): void;
  /** Skip view animations (the OS reduced-motion preference); optional so older builds and mocks work. */
  setReducedMotion?(on: boolean): void;
  /** Declare whether the host has a hover-capable pointer; optional so older builds and mocks work. */
  setHoverCapable?(hover: boolean): void;
  /** Dev/e2e-only local editable board fixture (absent from release builds). */
  openLocalFixture?(boardId: string, hashes: string[]): void;
  /** Embed mode (`ref_core::embed`): items of the embedding page, no link and no sync. */
  embedOpen?(payload: string, editable: boolean): void;
  embedInsert?(payload: string, x?: number, y?: number, world?: boolean): void;
  embedPatch?(changes: string): void;
  embedSet?(key: string, value: string): void;
  embedExport?(): string;
  embedSelection?(): string[];
  embedRevision?(): number;
  tick(nowMs: number): void;
  sendNow(nowMs: number): number;                              // send local edits now; ms to wait before retrying (0 = none)
  pointer(kind: 'down' | 'move' | 'up' | 'cancel' | 'hold', id: number, x: number, y: number,
          button: number, mods: number, device: 'mouse' | 'touch' | 'pen', clicks: number,
          pressure: number): void;
  /** `precise`: the browser event looks like trackpad input; the core applies the `trackpadGestures` setting to it. */
  wheel(x: number, y: number, dx: number, dy: number, mods: number, precise?: boolean): void;
  pinch(x: number, y: number, scale: number, dx: number, dy: number): void;
  key(key: string, code: string, mods: number, down: boolean): boolean;   // true: handled
  ui(panel: string, id: string, value: unknown): void;
  screenColor?(request: number, color: string | null, available: boolean): void;
  takeFrames(): Uint8Array[];          // canvas frames, docs/native-canvas.md
  panels(): string[];                  // panels that exist now
  panel(name: string): string | null;  // ui::Node as JSON
  /** Place the measured player within a canvas-space rectangle, in CSS pixels. */
  playerPosition?(width: number, height: number, x: number, y: number,
                  areaWidth: number, areaHeight: number): [number, number] | null;
  takeEffects(): ShellEffect[];        // openUrl, copy, fullscreen, wakeLock, title, media
  themeCss(): string;                  // CSS variables from ref_core::theme
  /** Colour is packed RRGGBBAA. Mixed runs bake its RGB and apply opacity at draw time. */
  rasterText(text: string, family: string, size: number, weight: number, italic: boolean,
             spacing: number, scale: number, color?: number, devicePpem?: number): TextRaster | null;
  /** Whether the `sharpText` setting (distance-field canvas text) is on. */
  sharpText(): boolean;
  /** Whether UI chrome stays pinned visible (default true). */
  chromePinned?(): boolean;
  /** Start of a frame: glyph generation budget (ms) and the atlas page count (2 on phones, 4 on desktop). */
  glyphFrame(budgetMs: number, softPages?: number): void;
  /** Six vertices per glyph with x, y, u, v, em and premultiplied RGBA. Device ppem selects a bitmap strike. */
  glyphRun(nodeId: number, runIndex: number, text: string, family: string, size: number, weight: number,
           italic: boolean, spacing: number, x: number, baseline: number, color: number, devicePpem?: number): GlyphRun | null;
  glyphDropNode(nodeId: number): void;
  glyphClearNodes(): void;
  glyphUploads(): GlyphUpload[];
  glyphEpoch(): number;
  glyphReset(): void;
  glyphStats(): GlyphStats;
  lodSide(w: number, h: number, scale: number, previous: number, dpr: number, native: number): number;
  decodeImage(bytes: Uint8Array, maxSide: number): Rgba | null;            // TIFF, QOI
  blobReady(board: string, hash: string): void;                            // after the store has it
  /** The <video> pool / GIF player reports playback (Player panel time line). */
  mediaProgress(id: string, playing: boolean, time: number, duration: number): void;
  /** Accessible names for widget parts no node carries (core-translated). */
  labels(): Partial<Record<UiLabel, string>>;
  // Step 2 additions (spec 7).
  uiKey(panel: string, id: string, key: string, code: string, mods: number, text: string): boolean;
  textInput(value: string): void;
  textSelection(startUtf16: number, endUtf16: number): void;
  textKey(key: string, code: string, mods: number): boolean;   // true: handled
  textBlur(): void;
  dragFiles(over: boolean): void;
  drop(payload: DropPayload): void;                            // files, urls, html, text, at, fromPaste
  file(purpose: string, name: string, bytes: Uint8Array): void;   // after pickFile or fetch
  /** The PNG of an `extractFrame` effect (empty bytes: extraction failed). */
  framePng?(id: string, bytes: Uint8Array, dragOut: boolean): void;
  /** Register a drop-in language pack JSON for a shipped language; true when accepted. */
  registerLanguagePack?(code: string, json: string): boolean;
  /** A fetch reply or `replace` pick already stored in IndexedDB: metadata only, no bytes into wasm. False: send `file`. */
  filePrepared?(purpose: string, name: string, prepared: PreparedDropMeta): boolean;
  fileFailed(purpose: string, message: string): void;
  /** The answer to a `makeSmall` effect: a line `<asset> <look>[ <file>]` per copy. */
  smallMade?(board: string, made: string): void;
  /** Hash of a picture's small copy, and its blur: what stands in until the original is here. */
  smallFile?(asset: string): string | undefined;
  smallLook?(asset: string): Rgba | null;
  accepts(name: string, size: number): string | null;          // null: ok, else the core's message
  primeMedia(hash: string, dhash: bigint | null): void;
  overlay(): string | null;                                    // ref_scene::overlay as JSON, with the cursor name
  flush(): void;                                               // save and send now
  /** The page was hidden or shown again: others stop or start seeing this person's pointer and selection. */
  setAway?(away: boolean): void;
  pending(): { unsent: boolean; uploads: string[]; pins?: string[] };  // uploads: hashes no peer has received yet; pins: originals only this device holds
  addFont(ttf: Uint8Array): void;                                          // Plus Jakarta Sans, IBM Plex Mono, fallbacks
  /** Redial the relay and peers now (network back, page shown again). */
  reconnect(): void;
  /** Fetch one missing original of the open `board` now (an output needs it; `BlobStore.requestBlob`). */
  requestBlob?(board: string, hash: string): void;
  status(): { state: 'idle' | 'connecting' | 'waiting' | 'live' | 'offline' | 'denied', peers: number };
}

/**
 * Keys of `App.labels()`; `slideOf` has `{current}` and `{total}` placeholders. `textEditor` / `editText` name the text
 * sink, `hue` / `shade` the colour sliders, `tools` the dock toolbar, `noFill` and `rgbR`/`rgbG`/`rgbB` parts of the
 * Colors widget.
 */
export type UiLabel = 'close' | 'dismiss' | 'decrease' | 'increase' | 'slideOf' | 'textEditor' | 'hue' | 'shade' | 'tools'
  | 'noFill' | 'rgbR' | 'rgbG' | 'rgbB' | 'editText' | 'appMenu';

/** World-space selection render request handled by the live Pixi renderer. */
export interface PngRender {
  rect: [number, number, number, number];
  scale: number;
  nodeIds: number[];
}

/** Adjust Color settings (`ref_editor::ImageAdjust`, camelCase). */
export interface ImageAdjust {
  exposure: number; contrast: number; highlights: number; shadows: number; saturation: number;
  temperature: number; tint: number; sepia: number; sharpness: number;
  levelsBlack?: number; levelsMid?: number; levelsWhite?: number;
}

/** Pixel edits of one image output, normalized to the upright source (`ref_core::export::EditSnapshot`). */
export interface ImageEdit {
  crop: [number, number, number, number];
  shape: 'rect' | 'ellipse' | 'lasso';
  mask: [number, number][] | null;
  flipX: boolean;
  flipY: boolean;
  grayscale: boolean;
  adjust: ImageAdjust | null;
}

/** One per-image output: the blob's exact bytes (`edit: null`) or a PNG rendered from it with `edit`. */
export interface ImageOutput { board: string; hash: string; mime: string; name: string; edit: ImageEdit | null }

// Types the spec names but does not define (section 7). Shapes are the closest sound reading; W6 may adjust.
export type ShellEffect =
  | { kind: 'pickScreenColor'; request: number }
  | { kind: 'openUrl'; url: string }
  | { kind: 'copy'; text: string }
  /** ONE clipboard item: the MiRef payload and/or a Pixi-rendered PNG (image-only copies have an empty `text`). */
  | { kind: 'copyRich'; text: string; render: PngRender | null }
  /** Put one already-processed PNG on the clipboard, with no MiRef text payload (`Effect::CopyImage`). */
  | { kind: 'copyImage'; png: Uint8Array }
  /** Render the selection via Pixi and save it as one PNG download (`Effect::RenderPng`). */
  | { kind: 'renderPng'; name: string; render: PngRender }
  /** Save one file via a browser download (`Effect::SaveFile`). */
  | { kind: 'download'; name: string; bytes: Uint8Array }
  /** Ask for a file name, download under that name, and rename the open board (`Effect::SaveFileAs`). */
  | { kind: 'downloadAs'; name: string; bytes: Uint8Array; prompt: string }
  /**
   * Per-image outputs read from the browser blob store (`Effect::ImageOutputs`): downloads, or ONE clipboard item
   * with `text` (the MiRef payload of Cmd/Ctrl+C). `fallback` renders the selection when the original is not here.
   */
  | { kind: 'imageOutputs'; target: 'download' | 'clipboard'; text: string; items: ImageOutput[]; fallback: PngRender | null }
  /** Save several files as sequential downloads (`Effect::SaveFiles`; no zip, no folder picker on web). */
  | { kind: 'downloadFiles'; files: { name: string; bytes: Uint8Array }[] }
  /** Read the current frame of a GIF/animated WebP/video item as a PNG and answer with `App.framePng`. */
  | { kind: 'extractFrame'; id: string; asset: string | null; dragOut: boolean }
  /** The CPU share (percent) the media worker pool may use (`cpuAllocationPct`). */
  | { kind: 'configurePerf'; cpuPct: number }
  | { kind: 'fullscreen'; on: boolean }
  | { kind: 'wakeLock'; on: boolean }
  | { kind: 'title'; text: string }
  | { kind: 'beginEdit'; id: string; text: string; selStart: number; selEnd: number }
  | { kind: 'textSelection'; start: number; end: number }
  | { kind: 'endEdit' }
  | { kind: 'pickFile'; purpose: string; extensions: string[]; multiple: boolean }
  | { kind: 'readClipboard' }
  | { kind: 'fetch'; url: string; purpose: string }
  /** Make small copies of these stored originals and answer with `App.smallMade`. */
  | { kind: 'makeSmall'; board: string; assets: string[] }
  | { kind: 'authSignIn'; url: string }
  | { kind: 'authCancel' }
  | { kind: 'focusUi'; id: string | null }
  /** Playback state for one GIF/video item; `time` is seconds (video) or a frame index (GIF). `asset`: its blob. */
  | { kind: 'media'; id: string; asset: string | null; playing: boolean; time: number; seek: number | null; loop: boolean;
      muted: boolean; volume: number; speed: number };

/** Alpha-only glyph mask, row-major, `width * height` bytes. */
export interface TextMask { width: number; height: number; left: number; top: number; data: Uint8Array; rgba?: false }
/** Mixed or bitmap-only run with premultiplied RGBA8 and outline RGB baked in. */
export type TextRaster = (TextMask | (Omit<TextMask, 'rgba'> & { rgba: true })) & {
  /** Device ppem interval where the selected strikes stay the same, [min, max). */
  minPpem?: number;
  maxPpem?: number;
};

/** One run's glyph quads in paint order. Page indices are local to their kind (0 field, 1 bitmap). */
export interface GlyphRun { verts: Float32Array; pages: Uint16Array; kinds?: Uint8Array; pending: boolean }
/** A cell rectangle to write into atlas page `page`. */
export interface GlyphUpload { page: number; kind?: number; x: number; y: number; width: number; height: number; data: Uint8Array }
export interface GlyphStats {
  glyphs: number; pages: number; plain: number; evicted: number;
  pageSize: number; range: number; guard: number; weightBias: number; bitmapPages?: number;
}

/** RGBA8 pixels, `width * height * 4` bytes. */
export interface Rgba { width: number; height: number; data: Uint8Array }


/** Metadata already computed by the media worker when the blob is stored in IndexedDB. */
export interface PreparedDropMeta {
  hash: string;
  mime: string;
  width: number;
  height: number;
  size: number;
  dhash: bigint | null;
  /** Several frames under a still-image MIME (animated WebP): placed as an animated item. */
  animated?: boolean;
}

/** What was dropped or pasted (spec 7). The core decides what to accept; TS only gathers it. Closest sound reading. */
export interface DropPayload {
  files: { name: string; bytes: Uint8Array; prepared?: PreparedDropMeta }[];
  urls: string[];
  html: string | null;
  text: string | null;
  at: { x: number; y: number } | null;
  fromPaste: boolean;
}

/** For the media worker, no App needed (spec 7). Exported by the wasm module. */
/** `null` when the bytes are not media or their header is malformed: the core then refuses the file. */
export type PrepareMedia = (bytes: Uint8Array) =>
  { hash: string; mime: string; width: number; height: number; dhash: bigint | null; animated?: boolean } | null;
