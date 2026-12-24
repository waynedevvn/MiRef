<script lang="ts">
  import type { PopoverWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel, inRow = false }: {
    node: UiNode;
    widget: PopoverWidget;
    panel: string;
    inRow?: boolean;
  } = $props();
  const ctx = getUiContext();

  // Escape on the open popover's trigger or inside it closes it (the core decides; page-level keys skip panels).
  // A field inside keeps its own Escape (revert) first.
  function onKeyDown(event: KeyboardEvent): void {
    if (event.key !== 'Escape' || !widget.open || event.defaultPrevented || event.isComposing) return;
    const target = event.target;
    if (target instanceof Element && target.closest('input, textarea, select, [contenteditable="true"]')) return;
    if (ctx?.uiKey?.(panel, node.id, event.key, event.code, 0, '')) {
      event.preventDefault();
      event.stopPropagation();
    }
  }
</script>

<div
  class="miref-popover"
  role="presentation"
  data-node-id={node.id}
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onkeydown={onKeyDown}
>
  <NodeRenderer node={widget.trigger} {panel} {inRow} />
  {#if widget.open}
    <div
      class="miref-popover-surface"
      style:width={widget.width ? `${widget.width}px` : undefined}
      role="presentation"
      onpointerdown={stopCanvasEvent}
      ontouchstart={stopCanvasEvent}
    >
      {#each node.children as child (child.id)}
        <NodeRenderer node={child} {panel} inRow={false} />
      {/each}
    </div>
  {/if}
</div>
