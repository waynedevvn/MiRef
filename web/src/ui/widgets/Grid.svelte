<script lang="ts">
  import type { GridWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: GridWidget; panel: string } = $props();
  let bounds = $state<DOMRectReadOnly>();
  const gap = 8;
  const minWidth = $derived(Math.max(1, widget.minWidth || 1));
  const columns = $derived(Math.max(1, Math.floor(((bounds?.width ?? 0) + gap) / (minWidth + gap))));
  const children = $derived(widget.maxRows === undefined
    ? node.children
    : node.children.slice(0, columns * widget.maxRows));
</script>

<div
  class="miref-grid"
  data-node-id={node.id}
  data-single-row={node.children.length <= columns ? '' : undefined}
  style:--grid-min={`${minWidth}px`}
  style:--grid-gap={`${gap}px`}
  bind:contentRect={bounds}
>
  {#each children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</div>

<style>
  .miref-grid {
    pointer-events: auto;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, var(--grid-min)), 1fr));
    gap: var(--grid-gap);
    width: 100%;
    min-width: 0;
  }
</style>
