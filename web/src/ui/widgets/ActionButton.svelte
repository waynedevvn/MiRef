<script lang="ts">
  import type { ActionButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ActionButtonWidget; panel: string } = $props();
  const ctx = getUiContext();
  const settingsLink = $derived(panel === 'settings' && node.id.startsWith('settings:page:'));
  const settingsBack = $derived(panel === 'settings' && node.id === 'settings:back');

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
  {#if widget.icon && !settingsLink}
    <Icon name={widget.icon} size={settingsBack ? 'xs' : undefined} />
  {/if}
  {#if widget.label}
    <span>{widget.label}</span>
  {/if}
  {#if settingsLink}
    {#if widget.shortcut}
      <span class="miref-settings-link-hint">{widget.shortcut}</span>
    {/if}
    <Icon name={widget.icon ?? 'chevron-right.svg'} size="xs" />
  {:else if widget.shortcut && !ctx.isTouch()}
    <kbd class="miref-kbd is-boxed">{widget.shortcut}</kbd>
  {/if}
</button>
