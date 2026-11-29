<script lang="ts">
  import type { ActionButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ActionButtonWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }
</script>

<button
  type="button"
  class={`miref-btn kind-${widget.kind}`}
  disabled={widget.disabled}
  data-node-id={node.id}
  onpointerdown={(e) => {
    stopCanvasEvent(e);
    keepTextFocus(e);
  }}
  onmousedown={keepTextFocus}
  onclick={handleClick}
>
  {#if widget.icon}
    <Icon name={widget.icon} />
  {/if}
  {#if widget.label}
    <span>{widget.label}</span>
  {/if}
  {#if widget.shortcut && !ctx.isTouch()}
    <kbd class="miref-kbd is-boxed">{widget.shortcut}</kbd>
  {/if}
</button>
