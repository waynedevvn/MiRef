// Editing in the browser (step 2, task E17): the text sink, media in, the context menu on a desktop right-click,
// blob pins and the "leave the page?" question. Nothing here decides anything about the board: the core says
// whether this tab edits (its editor panels), what a key or a file means, and what is still unsent.
import type { App, ShellEffect, StartOptions } from '../api';
import type { InputController } from '../input';
import { attachMediaIn, failureCode, type MediaInController } from '../media';
import { maxBlobBytes, type Platform } from '../platform';
import { TextSink, type CaretRect } from '../text';

/**
 * Media limits by device class (spec 6.5 "Caps"); the core checks them in `accepts` before a file is read. A file is
 * as big as the blob store keeps (256 MiB on desktop, Keeper's wire cap), so an accepted import is never an upload
 * that cannot be stored or sent.
 */
export function mediaLimits(phone: boolean): StartOptions['limits'] {
  return phone
    ? { maxFileBytes: maxBlobBytes(true), maxFiles: 50, maxPixels: 64_000_000 }
    : { maxFileBytes: maxBlobBytes(false), maxFiles: 200, maxPixels: 256_000_000 };
}

/** Panels only an editor gets (crates/miref-web `EDITOR_PANELS` minus the viewer's): their presence means "edit". */
const EDITOR_ONLY = new Set(['dock', 'contextMenu', 'properties', 'layers']);

export function isEditing(panels: readonly string[]): boolean {
  return panels.some((p) => EDITOR_ONLY.has(p));
}

/** A right button lifted within this many CSS px of where it went down opens the menu (as the desktop shell). */
const RIGHT_CLICK_SLOP = 4;

export interface EditingOptions {
  app: App;
  platform: Platform;
  surface: HTMLElement;
  touch: boolean;
  /** The compiled core for the media worker (null with the mock: the worker falls back). */
  wasmModule: WebAssembly.Module | null;
  board(): string | null;
  caretRect(): CaretRect | null;
  wake(): void;
  input(): InputController | null;
  /** Called when board text editing starts (`true`) or ends (`false`). */
  onTextEditingChange?: (editing: boolean) => void;
}

export interface Editing {
  /** The core's editor panels came or went (role change, link opened). */
  setEditing(on: boolean): void;
  /** Text and media effects, applied inside the caller's handler; returns the others. */
  handleEffects(effects: ShellEffect[]): ShellEffect[];
  /** Once per frame after the overlay is applied: keeps the text area at the caret. */
  update(): void;
  /** Pins the open board's originals no peer or Keeper holds (`pending().pins`) so the store never evicts the only copy. */
  syncPins(): void;
  destroy(): void;
}

export function createEditing(o: EditingOptions): Editing {
  let sink: TextSink | null = null;
  let media: MediaInController | null = null;
  let editing = false;
  let pinned = '';

  const drain = () => o.input()?.drainEffects();

  // A fire-and-forget blob write that fails (storage full) is reported like any failed file.
  o.platform.blobs.onError = (_hash, err) => {
    o.app.fileFailed('drop', failureCode(err));
    o.wake();
  };

  const ensureSink = () => {
    sink ??= new TextSink(o.app, {
      surface: o.surface,
      caretRect: o.caretRect,
      afterCall: drain,
      onEditingChange: o.onTextEditingChange,
      label: o.app.labels().editText,
    });
    return sink;
  };

  // Desktop right-click: the canvas context menu at the pointer (plan review 11a; the desktop shell does the same
  // after the pointer-up it sends). The core ignores it when this tab may not edit.
  let rightDown: { id: number; x: number; y: number } | null = null;
  const local = (e: PointerEvent) => {
    const r = o.surface.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  };
  const onDown = (e: PointerEvent) => {
    rightDown = e.pointerType === 'mouse' && e.button === 2 ? { id: e.pointerId, ...local(e) } : null;
  };
  const onUp = (e: PointerEvent) => {
    const d = rightDown;
    rightDown = null;
    if (!d || e.pointerId !== d.id || e.button !== 2 || !editing) return;
    const p = local(e);
    if (Math.hypot(p.x - d.x, p.y - d.y) >= RIGHT_CLICK_SLOP) return;
    o.input()?.ui('contextMenu', `ctx:open:${Math.round(p.x)},${Math.round(p.y)}`, null);
  };
  o.surface.addEventListener('pointerdown', onDown);
  o.surface.addEventListener('pointerup', onUp);

  // Comment changes can also be pending when the board canvas is read-only.
  const onBeforeUnload = (e: BeforeUnloadEvent) => {
    const before = o.app.pending();
    const dirtyFiles = (o.platform.files?.pendingWrites ?? 0) > 0;
    if (!before.unsent && before.uploads.length === 0 && !dirtyFiles) return;
    if (before.unsent || before.uploads.length > 0) o.app.flush();
    o.platform.files?.flush?.();
    const p = o.app.pending();
    if (!p.unsent && p.uploads.length === 0) return;
    e.preventDefault();
    e.returnValue = ''; // older browsers need it set
  };
  window.addEventListener('beforeunload', onBeforeUnload);

  return {
    setEditing(on) {
      if (on === editing) return;
      editing = on;
      if (on) {
        ensureSink();
        media = attachMediaIn({
          app: o.app,
          surface: o.surface,
          board: o.board,
          blobs: o.platform.blobs,
          onWake: o.wake,
          phone: o.platform.phone,
          touch: o.touch,
          wasmModule: o.wasmModule ?? undefined,
        });
      } else {
        media?.destroy();
        media = null;
      }
    },
    handleEffects(effects) {
      let rest = effects;
      if (sink && rest.length) rest = sink.handleEffects(rest);
      if (media && rest.length) {
        const auth = rest.filter((e) => e.kind === 'fetch' && e.purpose.startsWith('auth:google-certs:'));
        rest = auth.length ? [...auth, ...media.handleEffects(rest.filter((e) => !auth.includes(e)))] : media.handleEffects(rest);
      }
      return rest;
    },
    update() {
      sink?.update();
    },
    syncPins() {
      const board = o.board();
      if (board === null) return; // no board open yet: nothing of ours to pin, and other boards keep their pins
      // Every original only this device holds: unconfirmed uploads plus a local board's originals.
      const pending = o.app.pending();
      const pins = pending.pins ?? pending.uploads;
      const key = `${board}\n${pins.slice().sort().join(',')}`;
      if (key === pinned) return;
      pinned = key;
      void o.platform.blobs.setPinned(board, pins).catch((e) => console.warn('miref: pinning blobs failed', e));
    },
    destroy() {
      o.surface.removeEventListener('pointerdown', onDown);
      o.surface.removeEventListener('pointerup', onUp);
      window.removeEventListener('beforeunload', onBeforeUnload);
      o.platform.blobs.onError = null;
      media?.destroy();
      sink?.destroy();
      media = null;
      sink = null;
    },
  };
}
