<script lang="ts">
  import type { StepperWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { keepTextFocus } from './focus';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: StepperWidget; panel: string } = $props();
  const ctx = getUiContext();

  function step(delta: number): void {
    ctx.emit(panel, node.id, delta);
  }

  // With presets the number is typed into and clicking it lists them. Open/closed is drawing state only.
  const options = $derived(widget.options ?? []);
  const listId = $derived(`stepper-list-${node.id}`);
  const optId = (i: number) => `stepper-opt-${node.id}-${i}`;

  let open = $state(false);
  let active = $state(-1);
  let keyboardNavigated = $state(false);
  let typed = $state<string | null>(null);
  let rootEl = $state<HTMLDivElement | null>(null);
  let listEl = $state<HTMLDivElement | null>(null);

  function scrollActiveIntoView(): void {
    if (active < 0) return;
    queueMicrotask(() => {
      const list = listEl;
      const option = list?.querySelectorAll<HTMLElement>('[role="option"]')[active];
      if (!list || !option) return;
      const top = option.offsetTop;
      const bottom = top + option.offsetHeight;
      if (top < list.scrollTop) list.scrollTop = top;
      else if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight;
    });
  }

  function setOpen(next: boolean): void {
    open = next;
    if (next) {
      const idx = options.findIndex((o) => o.value === (typed?.trim() || widget.value));
      active = idx;
      keyboardNavigated = false;
      scrollActiveIntoView();
    } else {
      active = -1;
      keyboardNavigated = false;
    }
  }

  function commit(): void {
    const raw = typed?.trim();
    typed = null;
    if (raw && raw !== widget.value) ctx.emit(panel, node.id, raw);
  }

  function choose(value: string): void {
    setOpen(false);
    typed = null;
    if (value !== widget.value) ctx.emit(panel, node.id, value);
  }

  function onValueKey(event: KeyboardEvent): void {
    event.stopPropagation();
    const n = options.length;
    if (n > 0 && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
      event.preventDefault();
      if (!open) {
        setOpen(true);
        if (active < 0) active = event.key === 'ArrowDown' ? 0 : n - 1;
        keyboardNavigated = true;
        scrollActiveIntoView();
        return;
      }
      const delta = event.key === 'ArrowDown' ? 1 : -1;
      active = active < 0 ? (delta > 0 ? 0 : n - 1) : (active + delta + n) % n;
      keyboardNavigated = true;
      scrollActiveIntoView();
    } else if (n > 0 && open && typed === null && (event.key === 'Home' || event.key === 'End')) {
      event.preventDefault();
      active = event.key === 'Home' ? 0 : n - 1;
      keyboardNavigated = true;
      scrollActiveIntoView();
    } else if (event.key === 'Enter') {
      event.preventDefault();
      if (open && keyboardNavigated && active >= 0 && active < n) {
        choose(options[active].value);
      } else {
        setOpen(false);
        commit();
      }
    } else if (event.key === 'Escape') {
      event.preventDefault();
      typed = null;
      setOpen(false);
      if (panel === 'selection') ctx.resumeTextEdit?.();
    }
  }

  function handleFocusOut(event: FocusEvent): void {
    const next = event.relatedTarget as Node | null;
    if (!next || !rootEl?.contains(next)) {
      if (open) setOpen(false);
      commit();
    }
  }

  // A press anywhere outside closes the list.
  $effect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => {
      if (rootEl && !rootEl.contains(e.target as Node)) {
        setOpen(false);
        commit();
      }
    };
    window.addEventListener('pointerdown', onDown, true);
    return () => window.removeEventListener('pointerdown', onDown, true);
  });
</script>

<div
  class="miref-stepper"
  class:has-list={options.length > 0}
  role="group"
  aria-label={widget.label || undefined}
  data-node-id={node.id}
  bind:this={rootEl}
  onfocusout={handleFocusOut}
>
  <button
    type="button"
    class="miref-icon-btn"
    disabled={!widget.canDecrease}
    aria-label={ctx.label?.('decrease') ?? (widget.label || undefined)}
    onpointerdown={(e) => {
      stopCanvasEvent(e);
      keepTextFocus(e);
    }}
    onmousedown={keepTextFocus}
    onclick={() => step(-1)}
  >
    <Icon name="minus.svg" size="sm" />
  </button>
  {#if options.length > 0}
    <input
      class="miref-stepper-val miref-stepper-input"
      type="text"
      inputmode="numeric"
      autocomplete="off"
      aria-label={widget.label || undefined}
      role="combobox"
      aria-haspopup="listbox"
      aria-expanded={open}
      aria-controls={listId}
      aria-activedescendant={open && active >= 0 ? optId(active) : undefined}
      value={typed ?? widget.value}
      onpointerdown={stopCanvasEvent}
      onclick={() => setOpen(true)}
      oninput={(e) => {
        typed = e.currentTarget.value;
        keyboardNavigated = false;
        active = options.findIndex((o) => o.value === typed?.trim());
      }}
      onkeydown={onValueKey}
    />
    {#if open}
      <div
        class="miref-select-list miref-stepper-list"
        id={listId}
        role="listbox"
        tabindex="-1"
        aria-label={widget.label || undefined}
        bind:this={listEl}
        onpointerdown={stopCanvasEvent}
      >
        {#each options as opt, i (opt.value)}
          <div
            role="option"
            id={optId(i)}
            class="miref-stepper-opt"
            class:is-active={i === active}
            class:is-chosen={opt.value === widget.value}
            aria-selected={opt.value === widget.value}
            tabindex="-1"
            data-option-value={opt.value}
            onpointerdown={stopCanvasEvent}
            onmousedown={(e) => e.preventDefault()}
            onclick={() => choose(opt.value)}
            onkeydown={onValueKey}
          >
            <span>{opt.label}</span>
            {#if opt.value === widget.value}
              <Icon name="check.svg" size="sm" />
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  {:else}
    <span class="miref-stepper-val">{widget.value}</span>
  {/if}
  <button
    type="button"
    class="miref-icon-btn"
    disabled={!widget.canIncrease}
    aria-label={ctx.label?.('increase') ?? (widget.label || undefined)}
    onpointerdown={(e) => {
      stopCanvasEvent(e);
      keepTextFocus(e);
    }}
    onmousedown={keepTextFocus}
    onclick={() => step(1)}
  >
    <Icon name="plus.svg" size="sm" />
  </button>
</div>

<style>
  .miref-stepper.has-list {
    position: relative;
  }
  .miref-stepper-input {
    width: 34px;
    padding: 0;
    border: 0;
    background: transparent;
    font-family: inherit;
    cursor: pointer;
  }
  .miref-stepper-input:focus-visible {
    outline: none;
    border-radius: var(--r-xs);
    box-shadow: 0 0 0 2px var(--accent-focus-ring);
  }
  .miref-stepper-list {
    position: absolute;
    z-index: 30;
    top: calc(100% + 4px);
    left: 0;
    min-width: 72px;
    max-height: min(320px, 60vh);
    overflow-y: auto;
    padding: 4px;
    border: 1px solid var(--line);
    border-radius: var(--r-md);
    background: var(--menu-bg);
    box-shadow: var(--shadow-popover);
  }
  .miref-stepper-opt {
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
  .miref-stepper-opt > span {
    flex: 1;
  }
  .miref-stepper-opt:hover,
  .miref-stepper-opt.is-active {
    background: var(--island-hover);
    color: var(--ink-strong);
  }
  .miref-stepper-opt.is-chosen {
    color: var(--ink-strong);
  }
  :global(.miref-panels[data-touch='true']) .miref-stepper-opt {
    min-height: 44px;
  }
</style>
