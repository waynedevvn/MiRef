<script lang="ts">
  import type { SelectWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { computePopoverPlacement } from '../popoverPosition';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: SelectWidget; panel: string } = $props();
  const ctx = getUiContext();

  // Open/closed is drawing state only (like a hover); the chosen value always comes from the core.
  let open = $state(false);
  let active = $state(0);
  let rootEl = $state<HTMLDivElement | null>(null);
  let listEl = $state<HTMLDivElement | null>(null);

  const current = $derived(widget.options.find((o) => o.value === widget.value) ?? null);
  const inPeopleList = $derived(/^share:(member|guest):.*:role$/.test(node.id));
  const listId = $derived(`select-list-${node.id}`);
  const optId = (i: number) => `select-opt-${node.id}-${i}`;

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }

  function setOpen(next: boolean): void {
    open = next;
    if (next) {
      active = Math.max(0, widget.options.findIndex((o) => o.value === widget.value));
      queueMicrotask(() => listEl?.querySelectorAll<HTMLElement>('[role="option"]')[active]?.scrollIntoView?.({ block: 'nearest' }));
    }
  }

  function choose(value: string): void {
    setOpen(false);
    if (value !== widget.value) ctx.emit(panel, node.id, value);
  }

  function handleKeyDown(event: KeyboardEvent): void {
    const n = widget.options.length;
    if (n === 0) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp' || ((event.key === 'Home' || event.key === 'End') && open)) {
      event.preventDefault();
      event.stopPropagation();
      if (!open) {
        setOpen(true);
        return;
      }
      if (event.key === 'Home') active = 0;
      else if (event.key === 'End') active = n - 1;
      else active = (active + (event.key === 'ArrowDown' ? 1 : -1) + n) % n;
      listEl?.querySelectorAll<HTMLElement>('[role="option"]')[active]?.scrollIntoView?.({ block: 'nearest' });
    } else if ((event.key === 'Enter' || event.key === ' ') && open) {
      event.preventDefault();
      event.stopPropagation();
      choose(widget.options[active].value);
    } else if (event.key === 'Escape' && open) {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
    }
  }

  function handleFocusOut(event: FocusEvent): void {
    const next = event.relatedTarget as Node | null;
    if (!next || !rootEl?.contains(next)) open = false;
  }

  // A press anywhere outside closes the list.
  $effect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (rootEl && !rootEl.contains(e.target as Node)) open = false;
    };
    window.addEventListener('pointerdown', onDown, true);
    return () => window.removeEventListener('pointerdown', onDown, true);
  });

  $effect(() => {
    if (!inPeopleList || !rootEl || !listEl) return;
    const list = listEl;
    const anchor = rootEl.getBoundingClientRect();
    const { left, top, maxHeight } = computePopoverPlacement({
      anchor, popW: list.offsetWidth, popH: list.offsetHeight,
      minLeft: 4, maxRight: window.innerWidth - 4,
      minTop: 4, maxBottom: window.innerHeight - 4, gap: 4, preferRight: true,
    });
    Object.assign(list.style, { left: `${left}px`, top: `${top}px`, maxHeight: `${maxHeight}px` });
    const closeOnScroll = (event: Event) => {
      if (event.target !== list) setOpen(false);
    };
    window.addEventListener('scroll', closeOnScroll, true);
    window.addEventListener('resize', closeOnScroll);
    return () => {
      window.removeEventListener('scroll', closeOnScroll, true);
      window.removeEventListener('resize', closeOnScroll);
    };
  });
</script>

<div class="miref-select" class:has-label={Boolean(widget.label)} data-node-id={node.id} bind:this={rootEl} onfocusout={handleFocusOut}>
  {#if widget.label}
    <span class="miref-select-label" id={`select-label-${node.id}`}>{widget.label}</span>
  {/if}
  <button
    type="button"
    class="miref-select-trigger"
    role="combobox"
    aria-haspopup="listbox"
    aria-expanded={open}
    aria-controls={listId}
    aria-activedescendant={open ? optId(active) : undefined}
    aria-labelledby={widget.label ? `select-label-${node.id} select-value-${node.id}` : undefined}
    aria-label={!widget.label ? (current?.label ?? widget.value) : undefined}
    onpointerdown={handlePointerDown}
    onmousedown={keepTextFocus}
    onclick={() => setOpen(!open)}
    onkeydown={handleKeyDown}
  >
    {#if current?.icon}
      <Icon name={current.icon} size="sm" />
    {/if}
    <span class="miref-select-value" id={`select-value-${node.id}`}>{current?.label ?? widget.value}</span>
    <span class="miref-select-chevron"><Icon name={open ? 'chevron-up.svg' : 'chevron-down.svg'} size="sm" /></span>
  </button>
  {#if open}
    <div
      class="miref-select-list"
      class:people-role-menu={inPeopleList}
      role="listbox"
      id={listId}
      tabindex="-1"
      aria-label={widget.label || undefined}
      bind:this={listEl}
      onpointerdown={stopCanvasEvent}
    >
      {#each widget.options as opt, i (opt.value)}
        <div
          role="option"
          id={optId(i)}
          class="miref-select-opt"
          class:is-active={i === active}
          class:is-chosen={opt.value === widget.value}
          aria-selected={opt.value === widget.value}
          tabindex="-1"
          data-option-value={opt.value}
          onpointerdown={handlePointerDown}
          onmousedown={(e) => e.preventDefault()}
          onpointerenter={() => (active = i)}
          onclick={() => choose(opt.value)}
          onkeydown={handleKeyDown}
        >
          {#if opt.icon}
            <Icon name={opt.icon} size="sm" />
          {/if}
          <span>{opt.label}</span>
          {#if opt.value === widget.value}
            <Icon name="check.svg" size="sm" />
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .miref-select {
    pointer-events: auto;
    position: relative;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    width: auto;
    min-width: 0;
  }
  .miref-select.has-label {
    width: 100%;
  }
  .miref-select-label {
    min-width: 0;
    color: var(--ink);
    font-size: var(--text-sm);
  }
  .miref-select-trigger {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 120px;
    max-width: 100%;
    height: var(--ctl-h);
    padding: 0 8px 0 11px;
    border: 1px solid var(--line);
    border-radius: var(--r-sm);
    background: var(--well-bg);
    color: var(--ink-strong);
    font: inherit;
    font-size: var(--text-sm);
    cursor: pointer;
  }
  .miref-select-trigger:focus-visible {
    outline: none;
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-focus-ring);
  }
  .miref-select-value {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    text-align: start;
  }
  .miref-select-chevron {
    display: inline-flex;
    align-items: center;
    flex: none;
    color: var(--muted);
  }
  .miref-select-list {
    position: absolute;
    z-index: 30;
    top: calc(100% + 4px);
    right: 0;
    min-width: max(100%, 160px);
    max-height: min(320px, 60vh);
    overflow-y: auto;
    padding: 4px;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
    background: var(--menu-bg);
    box-shadow: var(--shadow-popover);
  }
  .miref-select-list.people-role-menu {
    position: fixed;
    inset: auto;
    min-width: 160px;
  }
  .miref-select-opt {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 28px;
    padding: 0 8px;
    border-radius: var(--r-xs);
    color: var(--ink);
    font-size: var(--text-sm);
    white-space: nowrap;
    cursor: pointer;
  }
  .miref-select-opt > span {
    flex: 1;
  }
  .miref-select-opt.is-active {
    background: var(--island-hover);
    color: var(--ink-strong);
  }
  .miref-select-opt.is-chosen {
    color: var(--ink-strong);
  }
  .miref-select-opt[data-option-value='__expires__'] {
    margin-top: 4px;
    padding-top: 4px;
    border-top: 1px solid var(--line);
    border-radius: 0 0 var(--r-xs) var(--r-xs);
  }
  .miref-select-opt[data-option-value='__remove__'] {
    color: var(--danger);
  }
  .miref-select-opt[data-option-value='__remove__'].is-active {
    background: var(--danger-bg);
    color: var(--danger);
  }
  :global(.miref-panels[data-touch='true']) .miref-select-trigger,
  :global(.miref-panels[data-touch='true']) .miref-select-opt {
    min-height: 44px;
  }
</style>
