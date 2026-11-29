<script lang="ts">
  import type { DockWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';

  let { node, widget, panel }: { node: UiNode; widget: DockWidget; panel: string } = $props();
  const ctx = getUiContext();

  /** Toolbar pattern: arrows along the dock (Home / End to the ends) move focus between its buttons. */
  function dockKey(event: KeyboardEvent): void {
    const next = widget.vertical ? 'ArrowDown' : 'ArrowRight';
    const prev = widget.vertical ? 'ArrowUp' : 'ArrowLeft';
    if (![next, prev, 'Home', 'End'].includes(event.key)) return;
    const dock = event.currentTarget as HTMLElement;
    const items = [...dock.querySelectorAll<HTMLElement>('button:not([disabled]), [tabindex="0"]')];
    if (items.length === 0) return;
    const at = items.indexOf(document.activeElement as HTMLElement);
    const n = items.length;
    const to = event.key === 'Home' ? 0
      : event.key === 'End' ? n - 1
      : event.key === next ? (at + 1) % n
      : (at - 1 + n) % n;
    event.preventDefault();
    event.stopPropagation();
    items[to].focus();
  }
</script>

<div
  class="miref-dock"
  class:is-vertical={widget.vertical}
  role="toolbar"
  tabindex="-1"
  aria-label={ctx.label?.('tools')}
  aria-orientation={widget.vertical ? 'vertical' : 'horizontal'}
  data-node-id={node.id}
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onwheel={stopCanvasEvent}
  onkeydown={dockKey}
>
  {#each node.children as child (child.id)}
    <NodeRenderer node={child} {panel} inRow={!widget.vertical} />
  {/each}
</div>

<style>
  .miref-dock {
    pointer-events: auto;
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: 2px;
    padding: 4px;
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    background: var(--island-bg);
    box-shadow: var(--shadow-island);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    max-width: 100%;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .miref-dock.is-vertical {
    flex-direction: column;
    overflow-x: visible;
    overflow-y: auto;
    max-height: 100%;
  }
  .miref-dock::-webkit-scrollbar {
    display: none;
  }
</style>
