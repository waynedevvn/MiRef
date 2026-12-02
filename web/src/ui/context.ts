import { getContext, setContext } from 'svelte';
import type { UiLabel } from '../api';
import type { BadgeTone, UiValue } from './types';

/** Floating-panel anchor coordinates from `ref_scene::Overlay` (E5, plan review finding 10). */
export interface PanelAnchors {
  /** Axis-aligned screen bounding box `[x, y, width, height]` of the active selection. */
  selectionBox?: [number, number, number, number] | null;
  /** Extra vertical clearance above `selectionBox[1]` for frame or page headings. */
  topLabelLift?: number;
  /** Item and camera key that stays stable while text changes its projected bounds. */
  selectionEditKey?: string;
  /** Screen position `[x, y]` of the open context menu (`Panel::ContextMenu`). */
  contextMenuAt?: [number, number] | null;
}

function isTuple(val: unknown, len: number): val is number[] {
  return Array.isArray(val) && val.length === len && val.every((n) => typeof n === 'number' && Number.isFinite(n));
}

/** Extract floating-panel anchor coordinates from `App.overlay()` JSON without any geometry maths. */
export function parsePanelAnchors(raw: string | null | undefined): PanelAnchors | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== 'object') return null;
    const selectionBox = isTuple(parsed.selectionBox, 4)
      ? (parsed.selectionBox as [number, number, number, number])
      : null;
    const topLabelLift =
      typeof parsed.topLabelLift === 'number' && Number.isFinite(parsed.topLabelLift)
        ? parsed.topLabelLift
        : 0;
    const contextMenuAt = isTuple(parsed.contextMenuAt, 2)
      ? (parsed.contextMenuAt as [number, number])
      : null;
    const selectionEditKey = typeof parsed.selectionEditKey === 'string' ? parsed.selectionEditKey : undefined;
    return { selectionBox, topLabelLift, selectionEditKey, contextMenuAt };
  } catch {
    return null;
  }
}

export interface UiContext {
  emit: (panel: string, id: string, value: UiValue) => void;
  isTouch: () => boolean;
  iconBase: () => string;
  warnUnknown: (key: string) => void;
  /** Return focus to the canvas text editor if it is still active. */
  resumeTextEdit?: () => void;
  /** Core-translated accessible name (`App.labels`), or undefined when the core gives none. */
  label?: (key: UiLabel) => string | undefined;
  /**
   * `App.uiKey` (through the input controller so `afterInput` runs in the gesture): a navigation or submit key
   * pressed inside a panel input. `text` is the input's current draft. True when the core handled it.
   */
  uiKey?: (panel: string, id: string, key: string, code: string, mods: number, text: string) => boolean;
}

/** `slideOf` with its placeholders filled. */
export function fillLabel(template: string | undefined, values: Record<string, string | number>): string | undefined {
  if (!template) return undefined;
  return template.replace(/\{(\w+)\}/g, (m, k: string) => (k in values ? String(values[k]) : m));
}

const UI_CTX_KEY = Symbol('miref-ui-ctx');
const warnedUnknown = new Set<string>();

export function setUiContext(ctx: UiContext): void {
  setContext(UI_CTX_KEY, ctx);
}

export function getUiContext(): UiContext {
  return getContext<UiContext>(UI_CTX_KEY);
}

export function warnUnknownOnce(key: string): void {
  if (warnedUnknown.has(key)) return;
  warnedUnknown.add(key);
  console.warn(`[miref-ui] unknown widget: ${key}`);
}

export function resetUnknownWarnings(): void {
  warnedUnknown.clear();
}

export function sanitizeIconName(file: string): string {
  return file.replace(/[^a-zA-Z0-9._-]/g, '');
}

export function iconUrl(base: string, file: string): string {
  const clean = sanitizeIconName(file);
  const prefix = base.endsWith('/') ? base : `${base}/`;
  return `${prefix}${clean}`;
}

export function peerColorVar(index: number): string {
  const slot = ((Math.trunc(index) % 5) + 5) % 5;
  return `var(--peer-${slot})`;
}

export function badgeToneClass(tone: BadgeTone): string {
  if (typeof tone === 'string') return `tone-${tone}`;
  return 'tone-peer';
}

export function badgePeerColor(tone: BadgeTone): string | null {
  if (typeof tone === 'object' && tone !== null && typeof tone.peer === 'number') {
    return peerColorVar(tone.peer);
  }
  return null;
}

export function stopCanvasEvent(event: Event): void {
  event.stopPropagation();
}
