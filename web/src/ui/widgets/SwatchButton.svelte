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
    {#if widget.style === 'text'}
      <span class="miref-swatch-text" aria-hidden="true">
        <svg
          class="miref-swatch-text-glyph"
          viewBox="0 0 16 13"
          fill="none"
          stroke="currentColor"
          stroke-width="1.65"
          stroke-linecap="round"
          stroke-linejoin="round"
        >
          <path d="M4.25 11.25 8 2 11.75 11.25M5.35 8.6h5.3" />
        </svg>
        <span
          class="miref-swatch-text-bar"
          class:is-none={!widget.swatch}
          style:background-color={widget.swatch || undefined}
        ></span>
      </span>
    {:else}
      <span
        class="miref-swatch-btn-chip"
        class:is-none={!widget.swatch}
        style:background-color={widget.swatch || undefined}
      ></span>
    {/if}
  </button>
  {#if !ctx.isTouch() && widget.label}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.label}</span>
  {/if}
</span>
