<script lang="ts">
  import type { ToastWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ToastWidget; panel: string } = $props();
  const ctx = getUiContext();

  const iconName = $derived(
    widget.tone === 'error'
      ? 'error-circle.svg'
      : widget.tone === 'warn'
        ? 'shield-alert.svg'
        : 'check.svg'
  );

  function dismiss(): void {
    ctx.emit(panel, node.id, null);
  }
</script>

<div
  class={`miref-toast tone-${widget.tone}`}
  role={widget.tone === 'error' ? 'alert' : 'status'}
  data-node-id={node.id}
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onwheel={stopCanvasEvent}
>
  <span class="miref-toast-ico">
    <Icon name={iconName} />
  </span>
  <div class="miref-toast-copy">
    <span class="miref-toast-title">{widget.title}</span>
    {#if widget.body}
      <span class="miref-toast-body">{widget.body}</span>
    {/if}
  </div>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={true} />
  {/each}
  {#if widget.dismissible}
    <button
      type="button"
      class="miref-toast-close"
      aria-label={ctx.label?.('dismiss') ?? widget.title}
      data-toast-dismiss={node.id}
      onpointerdown={stopCanvasEvent}
      onclick={dismiss}
    >
      <Icon name="close.svg" size="sm" />
    </button>
  {/if}
</div>
