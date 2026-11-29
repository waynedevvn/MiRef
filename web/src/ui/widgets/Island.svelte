<script lang="ts">
  import type { IslandWidget, UiNode } from '../types';
  import { stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: IslandWidget; panel: string } = $props();
</script>

<div
  class="miref-island"
  class:is-solid={widget.solid}
  role="presentation"
  data-node-id={node.id}
  style:gap={`${widget.gap}px`}
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onwheel={stopCanvasEvent}
>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={true} />
  {/each}
</div>
