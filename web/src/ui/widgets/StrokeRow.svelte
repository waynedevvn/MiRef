<script lang="ts">
  import type { StrokeRowWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: StrokeRowWidget; panel: string } = $props();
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
    class="miref-stroke-row"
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
    {#if widget.text}
      <span class="miref-stroke-name">{widget.text}</span>
    {:else}
      <span class="miref-stroke-name" aria-hidden="true"></span>
    {/if}
    {#if widget.value}
      <span class="miref-stroke-value">{widget.value}</span>
    {/if}
    <span class="miref-stroke-check">
      {#if widget.selected}
        <Icon name="check.svg" size="sm" />
      {/if}
    </span>
  </button>
  {#if !ctx.isTouch() && widget.label}
    <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{widget.label}</span>
  {/if}
</span>
