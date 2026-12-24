<script lang="ts">
  import type { GroupWidget, UiNode } from '../types';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: GroupWidget; panel: string } = $props();
  const headerAction = $derived(node.children[0]?.id === 'library:all:toggle'
    ? node.children[0]
    : undefined);
</script>

<section class="miref-group" data-node-id={node.id} aria-label={widget.title || undefined}>
  {#if headerAction}
    <div class="miref-group-header">
      <h3 class="miref-group-title">{widget.title}</h3>
      <div class="miref-group-action">
        <NodeRenderer node={headerAction} {panel} inRow={false} />
      </div>
    </div>
  {:else if widget.title}
    <h3 class="miref-group-title">{widget.title}</h3>
  {/if}
  {#each (headerAction ? node.children.slice(1) : node.children) as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={false} />
  {/each}
</section>

<style>
  .miref-group-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .miref-group-action {
    flex-shrink: 0;
    white-space: nowrap;
  }

  .miref-group:has(> :global([data-single-row])) .miref-group-action {
    visibility: hidden;
  }
</style>
