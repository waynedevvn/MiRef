<script lang="ts">
  import type { ThumbnailCardWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ThumbnailCardWidget; panel: string } = $props();
  const ctx = getUiContext();

  // The core separates metadata parts with a tab ("14 items\t2 min ago"); each part is its own span.
  const parts = $derived(widget.subtitle ? widget.subtitle.split('\t').filter((p) => p.length > 0) : []);
  const fill = $derived(widget.previewColor && /^#[0-9a-fA-F]{3,8}$/.test(widget.previewColor) ? widget.previewColor : null);

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }
</script>

<button
  type="button"
  class="miref-thumb-card"
  class:is-selected={widget.selected}
  aria-pressed={widget.selected ? true : undefined}
  data-node-id={node.id}
  onpointerdown={handlePointerDown}
  onmousedown={keepTextFocus}
  onclick={() => ctx.emit(panel, node.id, null)}
  ondblclick={() => ctx.emit(panel, node.id, { type: 'doubleClick' })}
>
  <span class="miref-thumb-frame" style:background-color={fill}>
    {#if widget.badge}
      <span class="miref-thumb-badge" class:is-live={widget.badgeLive}>
        {#if widget.badgeLive}<span class="miref-thumb-dot" aria-hidden="true"></span>{/if}
        <span>{widget.badge}</span>
      </span>
    {/if}
    {#if widget.pinned}
      <span class="miref-thumb-pin"><Icon name="pin.svg" size="xs" /></span>
    {/if}
  </span>
  <span class="miref-thumb-title" title={widget.title}>{widget.title}</span>
  {#if parts.length > 0}
    <span class="miref-thumb-meta">
      {#each parts as part, i (i)}
        <span>{part}</span>
      {/each}
    </span>
  {/if}
</button>

<style>
  .miref-thumb-card {
    pointer-events: auto;
    display: flex;
    flex-direction: column;
    gap: 4px;
    width: 100%;
    min-width: 0;
    padding: 8px;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
    background: var(--island-solid);
    color: var(--ink);
    font: inherit;
    text-align: start;
    cursor: pointer;
    box-shadow: var(--spec-top);
  }
  .miref-thumb-card:hover {
    background: var(--island-raised);
    border-color: var(--line-strong);
  }
  .miref-thumb-card:active {
    opacity: var(--opacity-pressed);
  }
  .miref-thumb-card:focus-visible {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-focus-ring);
  }
  .miref-thumb-card.is-selected {
    border-color: var(--gold-border);
    box-shadow: 0 0 0 2px var(--gold);
  }
  .miref-thumb-frame {
    position: relative;
    display: block;
    width: 100%;
    aspect-ratio: 16 / 10;
    border-radius: var(--r-sm);
    background: var(--graphite-void);
    margin-bottom: 4px;
    overflow: hidden;
  }
  .miref-thumb-badge {
    position: absolute;
    top: 6px;
    left: 6px;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 1px 6px;
    border-radius: var(--r-pill);
    background: var(--scrim);
    color: var(--ink-strong);
    font-size: var(--text-xs);
    font-weight: 600;
  }
  .miref-thumb-badge.is-live {
    background: var(--live-soft);
    color: var(--live);
  }
  .miref-thumb-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--live);
  }
  .miref-thumb-pin {
    position: absolute;
    top: 6px;
    right: 6px;
    display: inline-flex;
    padding: 3px;
    border-radius: var(--r-pill);
    background: var(--scrim);
    color: var(--gold);
  }
  .miref-thumb-title {
    min-width: 0;
    overflow: hidden;
    color: var(--ink-strong);
    font-size: var(--text-sm);
    font-weight: 600;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .miref-thumb-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 0 8px;
    color: var(--muted);
    font-size: var(--text-xs);
  }
</style>
