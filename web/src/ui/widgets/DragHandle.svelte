<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { DragHandleWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: DragHandleWidget; panel: string } = $props();
  const ctx = getUiContext();

  /** Bar position and pointer position at press time; the core gets `start + pointer delta` as the new top-left. */
  let drag: { id: number; px: number; py: number; left: number; top: number; el: HTMLElement } | null = null;

  /** Stop the drag and let go of the pointer; used by every way a drag can be abandoned. */
  function cancel(): void {
    if (!drag) return;
    const { el, id } = drag;
    drag = null;
    try {
      if (el.hasPointerCapture?.(id)) el.releasePointerCapture?.(id);
    } catch {
      // Capture already gone.
    }
    stopWatching();
  }

  function onKey(e: KeyboardEvent): void {
    if (e.key === 'Escape') {
      e.stopPropagation();
      cancel();
    }
  }
  function onVisibility(): void {
    if (document.visibilityState === 'hidden') cancel();
  }
  function watch(): void {
    window.addEventListener('keydown', onKey, true);
    window.addEventListener('blur', cancel);
    document.addEventListener('visibilitychange', onVisibility);
  }
  function stopWatching(): void {
    window.removeEventListener('keydown', onKey, true);
    window.removeEventListener('blur', cancel);
    document.removeEventListener('visibilitychange', onVisibility);
  }
  onDestroy(cancel);

  function onPointerDown(e: PointerEvent): void {
    // Never a canvas gesture, never a focus change.
    stopCanvasEvent(e);
    e.preventDefault();
    if (e.button !== 0) return;
    const bar = (e.currentTarget as HTMLElement).closest('.miref-selection-bar, [data-panel]');
    if (!bar) return;
    // Bar-local coordinates (the places the core stores), not client ones: a panned visual viewport offsets the two.
    const { offsetLeft, offsetTop } = bar as HTMLElement;
    const el = e.currentTarget as HTMLElement;
    drag = { id: e.pointerId, px: e.clientX, py: e.clientY, left: offsetLeft, top: offsetTop, el };
    el.setPointerCapture?.(e.pointerId);
    watch();
  }

  function onPointerMove(e: PointerEvent): void {
    if (!drag || drag.id !== e.pointerId) return;
    if ((e.buttons & 1) === 0) {
      cancel();
      return;
    }
    stopCanvasEvent(e);
    ctx.emit(panel, node.id, [drag.left + e.clientX - drag.px, drag.top + e.clientY - drag.py]);
  }

  function end(e: PointerEvent): void {
    if (drag?.id === e.pointerId) cancel();
  }
</script>

<span class="miref-tooltip-anchor">
  <button
    type="button"
    class="miref-drag-handle"
    aria-label={widget.tooltip}
    data-node-id={node.id}
    onpointerdown={onPointerDown}
    onpointermove={onPointerMove}
    onpointerup={end}
    onpointercancel={end}
    onlostpointercapture={end}
    onmousedown={(e) => e.preventDefault()}
    onclick={(e) => e.stopPropagation()}
    ondblclick={() => ctx.emit(panel, node.id, { type: 'doubleClick' })}
  >
    <Icon name="grip-horizontal.svg" />
  </button>
  {#if !ctx.isTouch() && widget.tooltip}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.tooltip}</span>
  {/if}
</span>
