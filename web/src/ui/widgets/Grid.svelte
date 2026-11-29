<script lang="ts">
  import type { GridWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: GridWidget; panel: string } = $props();
  const minWidth = $derived(Math.max(1, widget.minWidth || 1));
</script>

<div class="miref-grid" data-node-id={node.id} style:--grid-min={`${minWidth}px`}>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</div>

<style>
  .miref-grid {
    pointer-events: auto;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, var(--grid-min)), 1fr));
    gap: 8px;
    width: 100%;
    min-width: 0;
  }
</style>
