<script lang="ts">
  import type { TooltipWidget, UiNode } from '../types';
  import { getUiContext } from '../context';

  let { node, widget }: { node: UiNode; widget: TooltipWidget } = $props();
  const ctx = getUiContext();
</script>

{#if !ctx.isTouch()}
  <div class="miref-tooltip" role="tooltip" data-node-id={node.id}>
    <span>{widget.text}</span>
    {#if widget.shortcut}
      <kbd class="miref-kbd is-boxed">{widget.shortcut}</kbd>
    {/if}
  </div>
{/if}
