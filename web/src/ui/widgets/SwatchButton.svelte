<script lang="ts">
  import type { SwatchButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';

  let { node, widget, panel }: { node: UiNode; widget: SwatchButtonWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }
</script>

<span class="miref-tooltip-anchor">
  <button
    type="button"
    class="miref-swatch-btn"
    class:is-selected={widget.selected}
    disabled={widget.disabled}
    aria-label={widget.label}
    aria-pressed={widget.selected ? true : undefined}
    data-node-id={node.id}
    onpointerdown={(e) => {
      stopCanvasEvent(e);
      keepTextFocus(e);
    }}
    onmousedown={keepTextFocus}
    onclick={handleClick}
  >
    <span class="miref-swatch-btn-chip" class:is-none={!widget.swatch} style:background-color={widget.swatch || undefined}></span>
  </button>
  {#if !ctx.isTouch() && widget.label}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.label}</span>
  {/if}
</span>
