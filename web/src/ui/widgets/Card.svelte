<script lang="ts">
  import type { CardWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: CardWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }

  function activate(): void {
    ctx.emit(panel, node.id, null);
  }

  function handleClick(event: MouseEvent): void {
    // A child button (the title one included) reports itself; the card reports presses on its own surface.
    if ((event.target as Element).closest('button, input, [role="switch"]')) return;
    activate();
  }
</script>

<!-- A group, not a button: it holds buttons. Its title is the real button (keyboard and screen readers); a press
     anywhere else on the card surface does the same for the pointer. -->
<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
<div
  class="miref-card"
  class:is-selected={widget.selected}
  role="group"
  aria-label={widget.title}
  data-node-id={node.id}
  onpointerdown={handlePointerDown}
  onmousedown={keepTextFocus}
  onclick={handleClick}
>
  <button
    type="button"
    class="miref-card-text"
    aria-pressed={widget.selected ? true : undefined}
    onclick={activate}
  >
    <span class="miref-card-title">{widget.title}</span>
    {#if widget.subtitle}
      <span class="miref-card-subtitle">{widget.subtitle}</span>
    {/if}
  </button>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={true} />
  {/each}
</div>

<style>
  .miref-card {
    pointer-events: auto;
    display: flex;
    align-items: center;
    gap: 12px;
    width: 100%;
    min-height: 56px;
    padding: 12px 14px;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
    background: var(--well-bg);
    color: var(--ink);
    cursor: pointer;
    transition: border-color 120ms ease, background-color 120ms ease;
    box-sizing: border-box;
  }
  .miref-card:hover {
    border-color: var(--line-strong);
    background: var(--island-hover);
  }
  .miref-card:active {
    opacity: var(--opacity-pressed);
  }
  .miref-card:has(.miref-card-text:focus-visible) {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-focus-ring);
  }
  .miref-card.is-selected {
    border-color: var(--accent-border);
    background: var(--accent-soft);
  }
  .miref-card-text {
    display: flex;
    flex: 1;
    flex-direction: column;
    align-self: stretch;
    justify-content: center;
    gap: 2px;
    min-width: 0;
    /* Covers the card's full height (its 12 px padding) so the press target stays at least 44 px. */
    margin: -12px 0;
    padding: 12px 0;
    border: 0;
    background: none;
    color: inherit;
    font: inherit;
    text-align: start;
    cursor: inherit;
  }
  .miref-card-text:focus-visible {
    outline: none;
  }
  .miref-card-title {
    color: var(--ink-strong);
    font-size: var(--text-base);
    font-weight: 600;
  }
  .miref-card-subtitle {
    color: var(--muted);
    font-size: var(--text-sm);
  }
  :global(.miref-panels[data-touch='true']) .miref-card {
    min-height: 56px;
  }
</style>
