<script lang="ts">
  import { onMount } from 'svelte';
  import type { DialogWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: DialogWidget; panel: string } = $props();
  const ctx = getUiContext();
  let dialogEl: HTMLDivElement | undefined = $state();

  // Focus moves into the dialog, so Escape reaches it without a click first; it goes back when the dialog closes.
  onMount(() => {
    const before = document.activeElement as HTMLElement | null;
    dialogEl?.focus({ preventScroll: true });
    return () => {
      if (before?.isConnected) before.focus({ preventScroll: true });
    };
  });

  function close(): void {
    ctx.emit(panel, node.id, null);
  }

  function handleBackdropClick(event: MouseEvent): void {
    if (event.target === event.currentTarget) {
      close();
    }
  }

  function handleKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.stopPropagation();
      close();
    } else if (
      event.key === 'Enter' &&
      event.target === dialogEl &&
      !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey
    ) {
      // Enter on the dialog itself (a focused button clicks natively) takes the core's default, if it has one.
      if (ctx.uiKey?.(panel, node.id, event.key, event.code, 0, '')) {
        event.preventDefault();
        event.stopPropagation();
      }
    }
  }
</script>

<div
  class="miref-dialog-backdrop"
  role="presentation"
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onclick={handleBackdropClick}
  onkeydown={handleKeyDown}
>
  <div
    class="miref-dialog"
    role="dialog"
    aria-modal="true"
    aria-label={widget.title || undefined}
    tabindex="-1"
    data-node-id={node.id}
    bind:this={dialogEl}
  >
    <div class="miref-dialog-head">
      <h2 class="miref-dialog-title">{widget.title}</h2>
      <button
        type="button"
        class="miref-icon-btn"
        aria-label={ctx.label?.('close') ?? (widget.title || undefined)}
        data-dialog-close={node.id}
        onpointerdown={stopCanvasEvent}
        onclick={close}
      >
        <Icon name="close.svg" size="sm" />
      </button>
    </div>
    <div class="miref-dialog-body">
      {#each node.children as child (child.id)}
        <NodeRenderer node={child} {panel} inRow={false} />
      {/each}
    </div>
  </div>
</div>
