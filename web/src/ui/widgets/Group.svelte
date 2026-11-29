<script lang="ts">
  import type { GroupWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: GroupWidget; panel: string } = $props();
</script>

<section class="miref-group" data-node-id={node.id} aria-label={widget.title || undefined}>
  {#if widget.title}
    <h3 class="miref-group-title">{widget.title}</h3>
  {/if}
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</section>
