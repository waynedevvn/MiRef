<script lang="ts">
  import type { ToggleWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';

  let { node, widget, panel }: { node: UiNode; widget: ToggleWidget; panel: string } = $props();
  const ctx = getUiContext();

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, !widget.value);
  }
</script>

<button
  type="button"
  role="switch"
  class="miref-toggle"
  class:is-on={widget.value}
  aria-checked={widget.value}
  aria-label={widget.label || undefined}
  disabled={widget.disabled}
  data-node-id={node.id}
  onpointerdown={handlePointerDown}
  onmousedown={keepTextFocus}
  onclick={handleClick}
>
  {#if widget.label}
    <span class="miref-toggle-label">{widget.label}</span>
  {/if}
  <span class="miref-toggle-track" aria-hidden="true"><span class="miref-toggle-thumb"></span></span>
</button>

<style>
  .miref-toggle {
    pointer-events: auto;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    width: 100%;
    min-height: 28px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--ink);
    font: inherit;
    text-align: start;
    cursor: pointer;
  }
  .miref-toggle:disabled {
    cursor: default;
    opacity: var(--opacity-disabled);
  }
  .miref-toggle:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
    border-radius: var(--r-sm);
  }
  .miref-toggle-label {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .miref-toggle-track {
    position: relative;
    flex: none;
    width: 30px;
    height: 18px;
    border-radius: 999px;
    background: var(--line-strong);
    transition: background-color 120ms ease;
  }
  .miref-toggle-thumb {
    position: absolute;
    top: 2px;
    left: 2px;
    width: 14px;
    height: 14px;
    border-radius: 50%;
    background: var(--ink-strong);
    transition: transform 120ms ease;
  }
  .miref-toggle.is-on .miref-toggle-track {
    background: var(--accent);
  }
  .miref-toggle.is-on .miref-toggle-thumb {
    transform: translateX(12px);
  }
  :global(.miref-panels[data-touch='true']) .miref-toggle {
    min-height: 44px;
  }
</style>
