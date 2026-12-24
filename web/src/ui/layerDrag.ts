import type { UiValue } from './types';

/** Pointer travel (px) before a mouse/pen press becomes a layer reorder drag. */
export const LAYER_DRAG_THRESHOLD_PX = 5;
/** Hold duration (ms) before a touch press begins a layer drag (matches `pointer.ts` and `pen_touch.rs`). */
export const LAYER_LONG_PRESS_MS = 500;
/** Touch movement (px) allowed before the long-press timer fires without cancelling for scroll. */
export const LAYER_TOUCH_SLOP_PX = 8;
/** Distance (px) from the list's left edge where dragging an indented row drops it out to root. */
export const LAYER_OUTDENT_ZONE_PX = 20;
/** Distance (px) from the scrollable list's top/bottom edge where auto-scroll engages. */
export const LAYER_AUTOSCROLL_EDGE_PX = 36;
/** Maximum auto-scroll step (px) per animation frame. */
export const LAYER_AUTOSCROLL_MAX_STEP_PX = 10;

const ROW_SELECTOR = '[data-node-id^="layers:row:"], [data-node-id^="layers:page:"]';
const BLOCKED_ID_PREFIXES = [
  'layers:toggle:',
  'layers:vis:',
  'layers:lock:',
  'layers:delete:',
  'layers:delete-page:',
  'layers:rename:',
  'layers:rename-btn:',
  'layers:page-up:',
  'layers:page-down:',
  'layers:status:',
  'layers:info:',
];

export interface ParsedLayerRow {
  id: string;
  indented: boolean;
  kind: 'row' | 'page';
  isGroup: boolean;
}

export interface LayerRowBox extends ParsedLayerRow {
  top: number;
  bottom: number;
}

export type LayerDropMode = 'before' | 'after' | 'into' | 'outdent';

export interface LayerDropTarget {
  mode: LayerDropMode;
  visualIndex: number;
  targetId: string;
  eventId: string;
}

export interface LayerDragOptions {
  emit: (panel: string, id: string, value: UiValue) => void;
}

/** Parse a `layers:row:` / `layers:row:indent:` / `layers:page:` node ID into drag metadata. */
export function parseLayerRowId(nodeId: string): ParsedLayerRow | null {
  if (nodeId.startsWith('layers:row:indent:')) {
    const id = nodeId.slice('layers:row:indent:'.length);
    if (!id) return null;
    return { id, indented: true, kind: 'row', isGroup: id.startsWith('group:') };
  }
  if (nodeId.startsWith('layers:row:')) {
    const id = nodeId.slice('layers:row:'.length);
    if (!id) return null;
    return { id, indented: false, kind: 'row', isGroup: id.startsWith('group:') };
  }
  if (nodeId.startsWith('layers:page:')) {
    const id = nodeId.slice('layers:page:'.length);
    if (!id) return null;
    return { id, indented: false, kind: 'page', isGroup: false };
  }
  return null;
}

/** True when a nested control inside a layer row should handle its own press instead of starting a drag. */
export function isLayerDragBlockedTarget(nodeId: string): boolean {
  return BLOCKED_ID_PREFIXES.some((prefix) => nodeId.startsWith(prefix));
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

function findRowIndex(rows: readonly LayerRowBox[], pointerY: number): number {
  for (let i = 0; i < rows.length; i += 1) {
    if (pointerY <= rows[i].bottom) {
      if (i > 0 && pointerY < rows[i].top) {
        const prevDist = pointerY - rows[i - 1].bottom;
        const nextDist = rows[i].top - pointerY;
        return prevDist <= nextDist ? i - 1 : i;
      }
      return i;
    }
  }
  return rows.length - 1;
}

/**
 * Resolve the drop target and visual indicator for a dragged hierarchy row.
 *
 * Matches `crates/ref-core/src/panels/layers.rs`:
 * - Group rows accept `layers:reparent:{src}:{group}` (highlighted row).
 * - Outdenting an indented row into the left gutter emits `layers:reparent:{src}:root`.
 * - Non-group / page rows emit `layers:reorder:{src}:{dst}`, adjusted so the before/after
 *   indicator line matches `reorder_onto`'s direction (`src_idx > dst_idx` places above `dst`,
 *   `src_idx < dst_idx` places below `dst`) without accidentally redirecting through a group row.
 */
export function computeLayerDropTarget(input: {
  src: LayerRowBox;
  srcIndex: number;
  rows: readonly LayerRowBox[];
  pointerX: number;
  pointerY: number;
  listLeft: number;
}): LayerDropTarget | null {
  const { src, srcIndex, rows, pointerX, pointerY, listLeft } = input;
  if (rows.length === 0) return null;

  const hoveredIdx = findRowIndex(rows, pointerY);
  const hovered = rows[hoveredIdx];

  if (src.kind === 'row' && src.indented && pointerX <= listLeft + LAYER_OUTDENT_ZONE_PX) {
    return {
      mode: 'outdent',
      visualIndex: hoveredIdx,
      targetId: 'root',
      eventId: `layers:reparent:${src.id}:root`,
    };
  }

  if (hovered.kind !== src.kind) return null;

  if (hovered.isGroup) {
    if (hovered.id === src.id) return null;
    return {
      mode: 'into',
      visualIndex: hoveredIdx,
      targetId: hovered.id,
      eventId: `layers:reparent:${src.id}:${hovered.id}`,
    };
  }

  if (hoveredIdx === srcIndex) return null;

  const mid = (hovered.top + hovered.bottom) / 2;
  const before = pointerY < mid;

  if (src.kind === 'page') {
    return {
      mode: before ? 'before' : 'after',
      visualIndex: hoveredIdx,
      targetId: hovered.id,
      eventId: `layers:reorder:${src.id}:${hovered.id}`,
    };
  }

  if (before) {
    if (srcIndex > hoveredIdx) {
      return {
        mode: 'before',
        visualIndex: hoveredIdx,
        targetId: hovered.id,
        eventId: `layers:reorder:${src.id}:${hovered.id}`,
      };
    }
    if (hoveredIdx - 1 === srcIndex) return null;
    const prev = rows[hoveredIdx - 1];
    if (prev && !prev.isGroup && prev.kind === src.kind) {
      return {
        mode: 'before',
        visualIndex: hoveredIdx,
        targetId: prev.id,
        eventId: `layers:reorder:${src.id}:${prev.id}`,
      };
    }
    return {
      mode: 'after',
      visualIndex: hoveredIdx,
      targetId: hovered.id,
      eventId: `layers:reorder:${src.id}:${hovered.id}`,
    };
  }

  if (srcIndex < hoveredIdx) {
    return {
      mode: 'after',
      visualIndex: hoveredIdx,
      targetId: hovered.id,
      eventId: `layers:reorder:${src.id}:${hovered.id}`,
    };
  }
  if (hoveredIdx + 1 === srcIndex) return null;
  const next = rows[hoveredIdx + 1];
  if (next && !next.isGroup && next.kind === src.kind) {
    return {
      mode: 'after',
      visualIndex: hoveredIdx,
      targetId: next.id,
      eventId: `layers:reorder:${src.id}:${next.id}`,
    };
  }
  return {
    mode: 'before',
    visualIndex: hoveredIdx,
    targetId: hovered.id,
    eventId: `layers:reorder:${src.id}:${hovered.id}`,
  };
}

/** Vertical scroll delta (px/frame) when the pointer approaches the top or bottom edge of the list. */
export function computeAutoScrollDelta(
  pointerY: number,
  containerTop: number,
  containerBottom: number,
  edgePx = LAYER_AUTOSCROLL_EDGE_PX,
  maxStep = LAYER_AUTOSCROLL_MAX_STEP_PX,
): number {
  if (edgePx <= 0 || maxStep <= 0) return 0;
  if (pointerY < containerTop + edgePx) {
    const ratio = clamp((containerTop + edgePx - pointerY) / edgePx, 0, 1);
    return -Math.ceil(ratio * maxStep);
  }
  if (pointerY > containerBottom - edgePx) {
    const ratio = clamp((pointerY - (containerBottom - edgePx)) / edgePx, 0, 1);
    return Math.ceil(ratio * maxStep);
  }
  return 0;
}

const DROP_CLASSES = ['is-drop-before', 'is-drop-after', 'is-drop-into', 'is-drop-outdent'] as const;

interface DragSession {
  pointerId: number;
  pointerType: string;
  startX: number;
  startY: number;
  lastX: number;
  lastY: number;
  srcEl: HTMLElement;
  src: ParsedLayerRow;
  label: string;
  active: boolean;
  timer: number | null;
  rafId: number | null;
  ghost: HTMLElement | null;
  target: LayerDropTarget | null;
  decoratedEl: HTMLElement | null;
}

/**
 * Svelte action attaching drag-to-reorder and drag-to-reparent pointer/touch handling
 * to the `.miref-layers-list` scroll container.
 */
export function layerDrag(container: HTMLElement, initialOptions: LayerDragOptions) {
  let options = initialOptions;
  let session: DragSession | null = null;
  let suppressClick = false;
  let suppressTimer: number | null = null;

  function clearDecorations(): void {
    if (session?.decoratedEl) {
      session.decoratedEl.classList.remove(...DROP_CLASSES);
      session.decoratedEl = null;
    }
    delete container.dataset.dropRoot;
  }

  function removeGhost(): void {
    if (session?.ghost) {
      session.ghost.remove();
      session.ghost = null;
    }
  }

  function positionGhost(x: number, y: number): void {
    const ghost = session?.ghost;
    if (!ghost) return;
    const maxLeft = Math.max(8, window.innerWidth - ghost.offsetWidth - 8);
    const maxTop = Math.max(8, window.innerHeight - ghost.offsetHeight - 8);
    ghost.style.left = `${Math.round(clamp(x + 12, 8, maxLeft))}px`;
    ghost.style.top = `${Math.round(clamp(y + 12, 8, maxTop))}px`;
  }

  function collectRows(): Array<{ el: HTMLElement; box: LayerRowBox }> {
    const out: Array<{ el: HTMLElement; box: LayerRowBox }> = [];
    for (const el of container.querySelectorAll<HTMLElement>(ROW_SELECTOR)) {
      const nodeId = el.dataset.nodeId;
      if (!nodeId) continue;
      const parsed = parseLayerRowId(nodeId);
      if (!parsed) continue;
      const rect = el.getBoundingClientRect();
      out.push({
        el,
        box: { ...parsed, top: rect.top, bottom: rect.bottom },
      });
    }
    return out;
  }

  function updateTarget(): void {
    if (!session || !session.active) return;
    const entries = collectRows();
    const srcIndex = entries.findIndex((entry) => entry.box.id === session!.src.id && entry.box.kind === session!.src.kind);
    if (srcIndex < 0) {
      clearDecorations();
      session.target = null;
      return;
    }
    const listRect = container.getBoundingClientRect();
    const target = computeLayerDropTarget({
      src: entries[srcIndex].box,
      srcIndex,
      rows: entries.map((e) => e.box),
      pointerX: session.lastX,
      pointerY: session.lastY,
      listLeft: listRect.left,
    });
    session.target = target;
    clearDecorations();
    if (!target) return;
    const targetEl = entries[target.visualIndex]?.el ?? null;
    if (targetEl) {
      targetEl.classList.add(`is-drop-${target.mode}`);
      session.decoratedEl = targetEl;
    }
    if (target.mode === 'outdent') {
      container.dataset.dropRoot = 'true';
    }
  }

  function stopAutoScroll(): void {
    if (session?.rafId !== null && session?.rafId !== undefined) {
      window.cancelAnimationFrame(session.rafId);
      session.rafId = null;
    }
  }

  function tickAutoScroll(): void {
    if (!session || !session.active) return;
    const rect = container.getBoundingClientRect();
    const delta = computeAutoScrollDelta(session.lastY, rect.top, rect.bottom);
    if (delta !== 0) {
      const prev = container.scrollTop;
      container.scrollTop += delta;
      if (container.scrollTop !== prev) {
        updateTarget();
      }
      session.rafId = window.requestAnimationFrame(tickAutoScroll);
    } else {
      session.rafId = null;
    }
  }

  function ensureAutoScroll(): void {
    if (!session || !session.active) return;
    const rect = container.getBoundingClientRect();
    const delta = computeAutoScrollDelta(session.lastY, rect.top, rect.bottom);
    if (delta !== 0 && session.rafId === null) {
      session.rafId = window.requestAnimationFrame(tickAutoScroll);
    } else if (delta === 0) {
      stopAutoScroll();
    }
  }

  function onKeyDown(e: KeyboardEvent): void {
    if (!session) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      endSession(false);
    }
  }

  function onBlur(): void {
    endSession(false);
  }

  function onVisibility(): void {
    if (document.visibilityState === 'hidden') endSession(false);
  }

  function onContextMenu(e: Event): void {
    if (session && (session.pointerType === 'touch' || session.active)) {
      e.preventDefault();
    }
  }

  function onTouchMove(e: TouchEvent): void {
    if (session?.active) {
      e.preventDefault();
    }
  }

  function armSuppressClick(): void {
    suppressClick = true;
    if (suppressTimer !== null) window.clearTimeout(suppressTimer);
    suppressTimer = window.setTimeout(() => {
      suppressClick = false;
      suppressTimer = null;
    }, 0);
  }

  function onClickCapture(e: MouseEvent): void {
    if (!suppressClick) return;
    suppressClick = false;
    if (suppressTimer !== null) {
      window.clearTimeout(suppressTimer);
      suppressTimer = null;
    }
    e.preventDefault();
    e.stopPropagation();
  }

  function endSession(commit: boolean): void {
    const s = session;
    if (!s) return;
    session = null;
    if (s.timer !== null) window.clearTimeout(s.timer);
    if (s.rafId !== null) window.cancelAnimationFrame(s.rafId);
    if (s.active) {
      s.srcEl.classList.remove('is-dragging');
      delete container.dataset.dragging;
      armSuppressClick();
      try {
        if (container.hasPointerCapture?.(s.pointerId)) {
          container.releasePointerCapture?.(s.pointerId);
        }
      } catch {
        // Capture already released.
      }
      if (commit && s.target) {
        options.emit('layers', s.target.eventId, null);
      }
    }
    if (s.decoratedEl) s.decoratedEl.classList.remove(...DROP_CLASSES);
    delete container.dataset.dropRoot;
    s.ghost?.remove();
    window.removeEventListener('keydown', onKeyDown, true);
    window.removeEventListener('blur', onBlur);
    document.removeEventListener('visibilitychange', onVisibility);
    container.removeEventListener('touchmove', onTouchMove);
  }

  function activateSession(s: DragSession): void {
    if (session !== s || s.active) return;
    s.active = true;
    s.timer = null;
    s.srcEl.classList.add('is-dragging');
    container.dataset.dragging = 'true';
    try {
      container.setPointerCapture?.(s.pointerId);
    } catch {
      // Synthetic events or detached pointers may throw.
    }
    const ghost = document.createElement('div');
    ghost.className = 'miref-layer-drag-ghost';
    ghost.textContent = s.label;
    ghost.setAttribute('aria-hidden', 'true');
    document.body.appendChild(ghost);
    s.ghost = ghost;
    positionGhost(s.lastX, s.lastY);
    updateTarget();
    ensureAutoScroll();
  }

  function isTargetBlocked(target: EventTarget | null, rowEl: HTMLElement): boolean {
    if (!(target instanceof Element)) return false;
    if (target.closest('input, textarea, select, [contenteditable="true"]')) return true;
    let cur: Element | null = target;
    while (cur && cur !== rowEl) {
      const nodeId = cur.getAttribute('data-node-id');
      if (nodeId && isLayerDragBlockedTarget(nodeId)) return true;
      cur = cur.parentElement;
    }
    return false;
  }

  function onPointerDown(e: PointerEvent): void {
    if (e.button !== 0 || session) return;
    const target = e.target instanceof Element ? e.target : null;
    const rowEl = target?.closest<HTMLElement>(ROW_SELECTOR) ?? null;
    if (!rowEl || !container.contains(rowEl)) return;
    if (isTargetBlocked(target, rowEl)) return;
    const nodeId = rowEl.dataset.nodeId;
    if (!nodeId) return;
    const src = parseLayerRowId(nodeId);
    if (!src) return;
    const labelEl = rowEl.querySelector<HTMLElement>('[data-node-id^="layers:item:"]');
    const label = (labelEl?.textContent ?? '').trim() || src.id;

    const s: DragSession = {
      pointerId: e.pointerId,
      pointerType: e.pointerType,
      startX: e.clientX,
      startY: e.clientY,
      lastX: e.clientX,
      lastY: e.clientY,
      srcEl: rowEl,
      src,
      label,
      active: false,
      timer: null,
      rafId: null,
      ghost: null,
      target: null,
      decoratedEl: null,
    };
    session = s;

    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisibility);
    container.addEventListener('touchmove', onTouchMove, { passive: false });

    if (e.pointerType === 'touch') {
      s.timer = window.setTimeout(() => activateSession(s), LAYER_LONG_PRESS_MS);
    }
  }

  function onPointerMove(e: PointerEvent): void {
    const s = session;
    if (!s || s.pointerId !== e.pointerId) return;
    if (s.pointerType !== 'touch' && (e.buttons & 1) === 0) {
      endSession(false);
      return;
    }
    s.lastX = e.clientX;
    s.lastY = e.clientY;
    const dist = Math.hypot(e.clientX - s.startX, e.clientY - s.startY);

    if (!s.active) {
      if (s.pointerType === 'touch') {
        if (dist > LAYER_TOUCH_SLOP_PX) {
          endSession(false);
        }
        return;
      }
      if (dist >= LAYER_DRAG_THRESHOLD_PX) {
        activateSession(s);
      }
      return;
    }

    e.preventDefault();
    e.stopPropagation();
    positionGhost(s.lastX, s.lastY);
    updateTarget();
    ensureAutoScroll();
  }

  function onPointerUp(e: PointerEvent): void {
    if (!session || session.pointerId !== e.pointerId) return;
    if (session.active) {
      session.lastX = e.clientX;
      session.lastY = e.clientY;
      updateTarget();
      e.preventDefault();
      e.stopPropagation();
    }
    endSession(session.active);
  }

  function onPointerCancel(e: PointerEvent): void {
    if (session?.pointerId === e.pointerId) endSession(false);
  }

  container.addEventListener('pointerdown', onPointerDown, true);
  window.addEventListener('pointermove', onPointerMove, true);
  window.addEventListener('pointerup', onPointerUp, true);
  window.addEventListener('pointercancel', onPointerCancel, true);
  container.addEventListener('lostpointercapture', onPointerCancel);
  container.addEventListener('contextmenu', onContextMenu);
  container.addEventListener('click', onClickCapture, true);

  return {
    update(next: LayerDragOptions): void {
      options = next;
    },
    destroy(): void {
      endSession(false);
      if (suppressTimer !== null) window.clearTimeout(suppressTimer);
      container.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('pointermove', onPointerMove, true);
      window.removeEventListener('pointerup', onPointerUp, true);
      window.removeEventListener('pointercancel', onPointerCancel, true);
      container.removeEventListener('lostpointercapture', onPointerCancel);
      container.removeEventListener('contextmenu', onContextMenu);
      container.removeEventListener('click', onClickCapture, true);
    },
  };
}
