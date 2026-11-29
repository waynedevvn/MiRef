<script lang="ts">
  import type { RowWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: RowWidget; panel: string } = $props();
</script>

<div class="miref-row" class:miref-toolbar-row={node.id === 'selection'} data-node-id={node.id} style:gap={`${widget.gap}px`}>
  {#each node.children as child, index (child.id)}
    <NodeRenderer node={child} {panel} inRow={true} position={{ index, count: node.children.length }} />
  {/each}
</div>
