<script lang="ts">
  import type { ButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ButtonWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }

  function handleDoubleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, { type: 'doubleClick' });
  }
</script>

<button
  type="button"
  class="miref-btn"
  class:is-selected={widget.selected}
  class:is-danger={widget.danger}
  disabled={widget.disabled}
  aria-pressed={widget.selected ? true : undefined}
  data-node-id={node.id}
  onpointerdown={(e) => {
    stopCanvasEvent(e);
    keepTextFocus(e);
  }}
  onmousedown={keepTextFocus}
  onclick={handleClick}
  ondblclick={handleDoubleClick}
>
  {#if widget.swatch}
    <span class="miref-btn-swatch" style:background-color={widget.swatch}></span>
  {:else if widget.icon}
    <Icon name={widget.icon} />
  {/if}
  {#if widget.label}
    <span>{widget.label}</span>
  {/if}
  <!-- Touch devices have no keyboard to press it with (owner's iPhone test, 22/11). -->
  {#if widget.shortcut && !ctx.isTouch()}
    <kbd class="miref-kbd miref-btn-shortcut">{widget.shortcut}</kbd>
  {/if}
</button>
