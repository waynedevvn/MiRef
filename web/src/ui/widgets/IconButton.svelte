<script lang="ts">
  import type { IconButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: IconButtonWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }
</script>

<span class="miref-tooltip-anchor">
  <button
    type="button"
    class="miref-icon-btn"
    class:is-selected={widget.selected}
    class:has-art={node.children.length > 0}
    disabled={widget.disabled}
    aria-label={widget.tooltip}
    aria-pressed={widget.selected ? true : undefined}
    data-node-id={node.id}
    onpointerdown={(e) => {
      stopCanvasEvent(e);
      keepTextFocus(e);
    }}
    onmousedown={keepTextFocus}
    onclick={handleClick}
  >
    {#if node.children.length > 0}
      <!-- The core may draw something else in the button (the phone top bar's brand mark as the app menu). -->
      {#each node.children as child (child.id)}
        <NodeRenderer node={child} {panel} inRow={true} />
      {/each}
    {:else}
      <Icon name={widget.icon} />
    {/if}
  </button>
  {#if !ctx.isTouch() && widget.tooltip}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.tooltip}</span>
  {/if}
</span>
