<script lang="ts">
  import type { StrokeButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';

  let { node, widget, panel }: { node: UiNode; widget: StrokeButtonWidget; panel: string } = $props();
  const ctx = getUiContext();
  const points = (path: [number, number][]): string => path.map(([x, y]) => `${x},${y}`).join(' ');
  const ink = $derived(widget.color || 'currentColor');

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }
</script>

<span class="miref-tooltip-anchor">
  <button
    type="button"
    class="miref-stroke-btn"
    class:is-selected={widget.selected}
    disabled={widget.disabled}
    aria-label={widget.label}
    aria-pressed={widget.selected ? true : undefined}
    data-node-id={node.id}
    style:height={`${widget.height}px`}
    onpointerdown={(e) => {
      stopCanvasEvent(e);
      keepTextFocus(e);
    }}
    onmousedown={keepTextFocus}
    onclick={handleClick}
  >
    <svg
      class="miref-stroke-preview"
      width={widget.length}
      height={widget.height}
      viewBox={`0 0 ${widget.length} ${widget.height}`}
      aria-hidden="true"
      focusable="false"
    >
      {#each widget.paths as path, index (index)}
        <polyline
          points={points(path)}
          fill="none"
          stroke={ink}
          stroke-width={Math.max(1, widget.width)}
          stroke-linecap="butt"
          stroke-linejoin="round"
        />
      {/each}
      {#each widget.dots as [cx, cy, r], index (index)}
        <circle {cx} {cy} r={r} fill={ink} />
      {/each}
    </svg>
    <span class="miref-stroke-btn-value">{widget.text}</span>
    {#if widget.arrow}
      <span class="miref-stroke-btn-arrow" aria-hidden="true">{widget.arrow}</span>
    {/if}
  </button>
  {#if !ctx.isTouch() && widget.label}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.label}</span>
  {/if}
</span>
