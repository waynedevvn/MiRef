<script lang="ts">
  import type { StackWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: StackWidget; panel: string } = $props();
</script>

<div class="miref-stack" data-node-id={node.id} style:gap={`${widget.gap}px`}>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</div>
