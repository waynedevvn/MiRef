<script lang="ts">
  import type { TabsWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: TabsWidget; panel: string } = $props();
  const ctx = getUiContext();

  function selectTab(value: string): void {
    ctx.emit(panel, node.id, value);
  }
</script>

<div class={`miref-tabs style-${widget.style}`} role="tablist" data-node-id={node.id}>
  {#each widget.options as opt (opt.value)}
    <button
      type="button"
      role="tab"
      class="miref-tab"
      class:is-active={opt.value === widget.value}
      aria-selected={opt.value === widget.value}
      data-tab-value={opt.value}
      onpointerdown={stopCanvasEvent}
      onclick={() => selectTab(opt.value)}
    >
      {#if opt.icon}
        <Icon name={opt.icon} size="sm" />
      {/if}
      <span>{opt.label}</span>
    </button>
  {/each}
</div>
