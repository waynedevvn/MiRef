<script lang="ts">
  import type { ButtonWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import { splitShortcutCells } from '../shortcutCells';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: ButtonWidget; panel: string } = $props();
  const ctx = getUiContext();
  const inMenu = $derived(panel === 'contextMenu' || panel === 'mainMenu');
  const isSubmenuTrigger = $derived(inMenu && widget.shortcut === '>');

  function handleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, null);
  }

  function handleDoubleClick(): void {
    if (widget.disabled) return;
    ctx.emit(panel, node.id, { type: 'doubleClick' });
  }

  function handlePointerEnter(): void {
    if (widget.disabled || ctx.isTouch() || panel !== 'contextMenu') return;
    if (isSubmenuTrigger) {
      ctx.emit(panel, node.id, null);
    } else if (!node.id.startsWith('ctx:react:')) {
      ctx.emit(panel, `ctx:hover:${node.id}`, null);
    }
  }
</script>

<button
  type="button"
  class="miref-btn"
  class:is-selected={widget.selected}
  class:is-danger={widget.danger}
  disabled={widget.disabled}
  aria-pressed={widget.selected ? true : undefined}
  data-node-id={node.id}
  onpointerdown={(e) => {
    stopCanvasEvent(e);
    keepTextFocus(e);
  }}
  onpointerenter={handlePointerEnter}
  onmousedown={keepTextFocus}
  onclick={handleClick}
  ondblclick={handleDoubleClick}
>
  {#if widget.swatch}
    <span class="miref-btn-swatch" style:background-color={widget.swatch}></span>
  {:else if widget.icon}
    <Icon name={widget.icon} />
  {/if}
  {#if widget.label}
    <span class="miref-btn-label">{widget.label}</span>
  {/if}
  {#if isSubmenuTrigger}
    <span class="miref-btn-chevron" aria-hidden="true">
      <Icon name="chevron-right.svg" size="xs" />
    </span>
  {:else if widget.shortcut && !ctx.isTouch()}
    <!-- Touch devices have no keyboard to press it with (owner's iPhone test, 22/11). -->
    {#if inMenu}
      <kbd class="miref-kbd miref-btn-shortcut miref-kbd-cells" aria-label={widget.shortcut}>
        {#each splitShortcutCells(widget.shortcut) as cell}
          <span class="miref-kbd-cell">{cell}</span>
        {/each}
      </kbd>
    {:else}
      <kbd class="miref-kbd miref-btn-shortcut">{widget.shortcut}</kbd>
    {/if}
  {/if}
</button>
