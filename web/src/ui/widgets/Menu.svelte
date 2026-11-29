<script lang="ts">
  import type { UiNode } from '../types';
  import { stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, panel }: { node: UiNode; panel: string } = $props();
  let menuEl: HTMLDivElement | undefined = $state();

  // The entries are the core's buttons: name them menu items so screen readers read a menu, not loose buttons.
  $effect(() => {
    void node;
    for (const b of menuEl?.querySelectorAll('button') ?? []) b.setAttribute('role', 'menuitem');
  });
</script>

<div
  class="miref-menu"
  role="menu"
  tabindex="-1"
  data-node-id={node.id}
  bind:this={menuEl}
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onwheel={stopCanvasEvent}
>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</div>
