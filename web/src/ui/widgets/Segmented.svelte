<script lang="ts">
  import type { SegmentedWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: SegmentedWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }

  function choose(value: string): void {
    if (value === widget.value) return;
    ctx.emit(panel, node.id, value);
  }

  // Radio-group keys: arrows pick the neighbouring option (the core owns the value and redraws).
  function handleKeyDown(event: KeyboardEvent): void {
    const step = event.key === 'ArrowRight' || event.key === 'ArrowDown' ? 1
      : event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 0;
    if (step === 0 || widget.options.length === 0) return;
    event.preventDefault();
    event.stopPropagation();
    const at = Math.max(0, widget.options.findIndex((o) => o.value === widget.value));
    const next = widget.options[(at + step + widget.options.length) % widget.options.length];
    choose(next.value);
    const group = event.currentTarget as HTMLElement;
    queueMicrotask(() => group.querySelector<HTMLElement>(`[data-option-value="${CSS.escape(next.value)}"]`)?.focus());
  }
  /** The one Tab stop: the chosen option, or the first when the value is none of them. */
  const tabStop = $derived(
    widget.options.some((o) => o.value === widget.value) ? widget.value : widget.options[0]?.value,
  );
</script>

<div
  class="miref-segmented"
  role="radiogroup"
  tabindex="-1"
  aria-label={widget.label || undefined}
  data-node-id={node.id}
  onkeydown={handleKeyDown}
>
  {#each widget.options as opt (opt.value)}
    <span class="miref-tooltip-anchor miref-segmented-anchor">
      <button
        type="button"
        role="radio"
        class="miref-segmented-opt"
        class:is-active={opt.value === widget.value}
        aria-checked={opt.value === widget.value}
        aria-label={opt.icon ? opt.label : undefined}
        tabindex={opt.value === tabStop ? 0 : -1}
        data-option-value={opt.value}
        onpointerdown={handlePointerDown}
        onmousedown={keepTextFocus}
        onclick={() => choose(opt.value)}
      >
        {#if opt.icon}
          <Icon name={opt.icon} size="sm" />
        {:else}
          <span>{opt.label}</span>
        {/if}
      </button>
      {#if opt.icon && !ctx.isTouch()}
        <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{opt.label}</span>
      {/if}
    </span>
  {/each}
</div>

<style>
  .miref-segmented {
    pointer-events: auto;
    display: inline-flex;
    align-items: stretch;
    gap: 2px;
    padding: 2px;
    border-radius: var(--r-sm);
    background: var(--well-bg);
    max-width: 100%;
  }
  .miref-segmented-anchor {
    flex: 1 1 0;
    min-width: 0;
  }
  .miref-segmented-opt {
    flex: 1 1 0;
    width: 100%;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 28px;
    min-height: 24px;
    padding: 0 8px;
    border: 0;
    border-radius: var(--r-xs);
    background: none;
    color: var(--muted);
    font: inherit;
    white-space: nowrap;
    cursor: pointer;
  }
  .miref-segmented-opt:hover {
    color: var(--ink-strong);
  }
  .miref-segmented-opt.is-active {
    background: var(--island-raised);
    color: var(--ink-strong);
  }
  .miref-segmented-opt:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  :global(.miref-panels[data-touch='true']) .miref-segmented-opt {
    min-width: 44px;
    min-height: 44px;
  }
</style>
