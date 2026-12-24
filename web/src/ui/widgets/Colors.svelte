<script lang="ts">
  import type { UiLabel } from '../../api';
  import type { ColorsWidget, UiNode, UiValue } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { forwardUiKey, keepTextFocus } from './focus';

  let { node, widget, panel, inRow = false }: {
    node: UiNode;
    widget: ColorsWidget;
    panel: string;
    inRow?: boolean;
  } = $props();
  const ctx = getUiContext();

  /** `ref_core::ui::HEX_PLACEHOLDER`: a format hint, the same in every language. */
  const HEX_PLACEHOLDER = '#ffffff';

  // Optional core labels for parts no node names (App.labels keys added by the glue; absent keys draw nothing).
  function coreLabel(key: string): string | undefined {
    return ctx.label?.(key as UiLabel);
  }

  const spec = $derived(widget.spectrum);
  const isClear = $derived(widget.value === '' || widget.value.toLowerCase() === 'transparent');
  // Settings adds a screen sampling button beside these controls. Keep the picker
  // folded even though the sample wrapper renders its children inline.
  const compact = $derived(widget.compact || (panel === 'settings' && inRow && node.id.startsWith('setting:')));
  const preview = $derived(isClear && spec ? rgbaCss(spec.currentRgba) : widget.value);
  const swatchId = $derived(spec ? `${node.id}:swatch` : node.id);
  /** A labelled full picker in a list (settings, properties) folds behind a colour well, as on the desktop. */
  const folds = $derived(spec !== null && widget.label !== '' && !inRow);
  let unfolded = $state(false);
  const expanded = $derived(!folds || unfolded);
  let compactRoot = $state<HTMLDivElement>();
  let compactTrigger = $state<HTMLButtonElement>();

  $effect(() => {
    if (!compact || !unfolded) return;
    const onClick = (event: MouseEvent) => {
      if (!compactRoot?.contains(event.target as Node)) unfolded = false;
    };
    window.addEventListener('click', onClick, true);
    return () => window.removeEventListener('click', onClick, true);
  });

  function compactKey(event: KeyboardEvent): void {
    if (event.key !== 'Escape' || !unfolded) return;
    event.preventDefault();
    event.stopPropagation();
    unfolded = false;
    compactTrigger?.focus({ preventScroll: true });
  }

  function rgbaCss(rgba: number): string {
    return `#${((rgba >>> 8) & 0xffffff).toString(16).padStart(6, '0')}`;
  }
  function safeColor(c: string): string | null {
    return /^#[0-9a-fA-F]{3,8}$/.test(c) ? c : null;
  }

  function emit(id: string, value: UiValue): void {
    ctx.emit(panel, id, value);
  }

  function handlePointerDown(event: PointerEvent): void {
    stopCanvasEvent(event);
    keepTextFocus(event);
  }

  /** Roving focus in the swatch radio group: one tab stop, arrows / Home / End move and choose (radio pattern). */
  const chosenSwatch = $derived(
    isClear ? -1 : widget.swatches.findIndex((sw) => widget.value.toLowerCase() === sw.value.toLowerCase()),
  );
  function swatchKey(event: KeyboardEvent, i: number): void {
    const n = widget.swatches.length;
    let j: number;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') j = (i + 1) % n;
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') j = (i - 1 + n) % n;
    else if (event.key === 'Home') j = 0;
    else if (event.key === 'End') j = n - 1;
    else return;
    event.preventDefault();
    event.stopPropagation();
    const radios = (event.currentTarget as HTMLElement).parentElement?.querySelectorAll<HTMLElement>('[role="radio"]');
    radios?.[j]?.focus();
    emit(swatchId, widget.swatches[j].value);
  }

  // Drags (spectrum square, hue bar, RGB channels) report live values and one `:commit` when released.
  let dragging = $state<string | null>(null);
  function dragStart(event: PointerEvent, part: string, report: (el: HTMLElement, e: PointerEvent) => void): void {
    event.stopPropagation();
    keepTextFocus(event);
    if (event.button !== 0 && event.pointerType === 'mouse') return;
    const el = event.currentTarget as HTMLElement;
    el.setPointerCapture?.(event.pointerId);
    dragging = part;
    report(el, event);
  }
  function dragMove(event: PointerEvent, part: string, report: (el: HTMLElement, e: PointerEvent) => void): void {
    if (dragging !== part) return;
    event.stopPropagation();
    report(event.currentTarget as HTMLElement, event);
  }
  function dragEnd(event: PointerEvent, part: string): void {
    if (dragging !== part) return;
    event.stopPropagation();
    dragging = null;
    (event.currentTarget as HTMLElement).releasePointerCapture?.(event.pointerId);
    emit(`${node.id}:commit`, null);
  }

  function frac(v: number): number {
    return Math.max(0, Math.min(1, v));
  }
  function reportSv(el: HTMLElement, e: PointerEvent): void {
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return;
    emit(`${node.id}:sv`, [frac((e.clientX - r.left) / r.width), frac((e.clientY - r.top) / r.height)]);
  }
  function reportHue(el: HTMLElement, e: PointerEvent): void {
    const r = el.getBoundingClientRect();
    if (r.width <= 0) return;
    emit(`${node.id}:hue`, frac((e.clientX - r.left) / r.width));
  }
  function reportChannel(ch: number): (el: HTMLElement, e: PointerEvent) => void {
    return (el, e) => {
      const r = el.getBoundingClientRect();
      if (r.width <= 0) return;
      emit(`${node.id}:rgb:${ch}`, Math.round(frac((e.clientX - r.left) / r.width) * 255));
    };
  }

  // Keyboard on the drag parts: arrows send the same events a drag would, then a commit.
  function nudge(event: KeyboardEvent, id: string, value: UiValue | null): void {
    if (value === null) return;
    event.preventDefault();
    event.stopPropagation();
    emit(id, value);
    emit(`${node.id}:commit`, null);
  }
  function arrow(event: KeyboardEvent): [number, number] | null {
    const big = event.shiftKey ? 10 : 1;
    switch (event.key) {
      case 'ArrowLeft': return [-big, 0];
      case 'ArrowRight': return [big, 0];
      case 'ArrowUp': return [0, -big];
      case 'ArrowDown': return [0, big];
      default: return null;
    }
  }
  function svKey(event: KeyboardEvent): void {
    const d = arrow(event);
    if (!d || !spec) return;
    nudge(event, `${node.id}:sv`, [frac(spec.sat + d[0] / 100), frac(1 - spec.val + d[1] / 100)]);
  }
  function hueKey(event: KeyboardEvent): void {
    const d = arrow(event);
    if (!d || !spec || d[0] === 0) return;
    nudge(event, `${node.id}:hue`, frac(spec.hue / 360 + d[0] / 360));
  }
  function channelKey(event: KeyboardEvent, ch: number): void {
    const d = arrow(event);
    if (!d || !spec || d[0] === 0) return;
    nudge(event, `${node.id}:rgb:${ch}`, Math.max(0, Math.min(255, spec.rgb[ch] + d[0])));
  }

  // Hex input: a draft while focused, committed on Enter or blur (the core validates and shows `error`).
  let hexDraft = $state('');
  let hexFocused = $state(false);
  $effect(() => {
    const incoming = isClear ? '' : widget.value;
    if (!hexFocused) hexDraft = incoming;
  });
  function commitHex(): void {
    const shown = isClear ? '' : widget.value;
    if (hexDraft !== shown) emit(`${node.id}:hex`, hexDraft);
  }
  function hexKey(event: KeyboardEvent): void {
    event.stopPropagation();
    if (forwardUiKey(ctx.uiKey, panel, `${node.id}:hex`, event, hexDraft)) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      commitHex();
    } else if (event.key === 'Escape') {
      hexDraft = isClear ? '' : widget.value;
      if (widget.compact) compactKey(event);
      else (event.currentTarget as HTMLInputElement).blur();
    }
  }

  const channels = [0, 1, 2] as const;
  const channelKeys = ['rgbR', 'rgbG', 'rgbB'] as const;
</script>

{#if compact}
  <div
    class="miref-popover miref-colors-compact"
    data-node-id={node.id}
    bind:this={compactRoot}
    role="presentation"
    onkeydown={compactKey}
    onfocusout={(event) => {
      if (event.relatedTarget && !compactRoot?.contains(event.relatedTarget as Node)) unfolded = false;
    }}
  >
    <button
      type="button"
      class="miref-colors-trigger"
      aria-expanded={unfolded}
      aria-controls={unfolded ? `colors-picker-${node.id}` : undefined}
      bind:this={compactTrigger}
      onpointerdown={stopCanvasEvent}
      onclick={() => (unfolded = !unfolded)}
    >
      <span class="miref-colors-role">{widget.label}</span>
      <span class="miref-colors-chip" style:background-color={safeColor(preview)} aria-hidden="true"></span>
      <span class="miref-colors-value">{preview}</span>
    </button>
    {#if unfolded}
      <div class="miref-popover-surface miref-colors-picker" id={`colors-picker-${node.id}`}>
        <div class="miref-colors">
          {@render picker()}
        </div>
      </div>
    {/if}
  </div>
{:else}
<div class="miref-colors" class:is-folded={!expanded} data-node-id={node.id}>
  {#if folds}
    <div class="miref-colors-head">
      <span class="miref-colors-label">{widget.label}</span>
      <button
        type="button"
        class="miref-colors-well"
        class:is-clear={isClear}
        aria-expanded={unfolded}
        aria-label={widget.label}
        data-colors-well={node.id}
        style:background-color={isClear ? null : safeColor(widget.value)}
        onpointerdown={handlePointerDown}
        onmousedown={keepTextFocus}
        onclick={() => (unfolded = !unfolded)}
      ></button>
    </div>
  {:else if widget.label}
    <span class="miref-colors-label">{widget.label}</span>
  {/if}

  {#if expanded}
    {@render picker()}
  {/if}
</div>
{/if}

{#snippet picker()}
    {#if widget.swatches.length > 0}
      <div class="miref-colors-swatches" role="radiogroup" aria-label={widget.label || undefined}>
        {#each widget.swatches as sw, i (`${i}:${sw.value}`)}
          {@const chosen = !isClear && widget.value.toLowerCase() === sw.value.toLowerCase()}
          <button
            type="button"
            role="radio"
            class="miref-colors-swatch"
            class:is-chosen={chosen}
            aria-checked={chosen}
            tabindex={i === (chosenSwatch >= 0 ? chosenSwatch : 0) ? 0 : -1}
            aria-label={sw.label}
            title={ctx.isTouch() ? undefined : sw.label}
            data-swatch-value={sw.value}
            style:background-color={safeColor(sw.value)}
            onpointerdown={handlePointerDown}
            onmousedown={keepTextFocus}
            onclick={() => emit(swatchId, sw.value)}
            onkeydown={(e) => swatchKey(e, i)}
          ></button>
        {/each}
      </div>
    {/if}

    {#if spec}
      <div
        class="miref-colors-sv"
        role="slider"
        tabindex="0"
        aria-label={widget.label || coreLabel('shade')}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(spec.sat * 100)}
        data-colors-part="sv"
        style:--hue-color={rgbaCss(spec.hueRgba)}
        onpointerdown={(e) => dragStart(e, 'sv', reportSv)}
        onpointermove={(e) => dragMove(e, 'sv', reportSv)}
        onpointerup={(e) => dragEnd(e, 'sv')}
        onpointercancel={(e) => dragEnd(e, 'sv')}
        onmousedown={keepTextFocus}
        onkeydown={svKey}
      >
        <span
          class="miref-colors-sv-marker"
          style:left={`${frac(spec.sat) * 100}%`}
          style:top={`${(1 - frac(spec.val)) * 100}%`}
          style:background-color={rgbaCss(spec.currentRgba)}
        ></span>
      </div>
      <div
        class="miref-colors-bar is-hue"
        role="slider"
        tabindex="0"
        aria-label={coreLabel('hue')}
        aria-valuemin={0}
        aria-valuemax={360}
        aria-valuenow={Math.round(spec.hue)}
        data-colors-part="hue"
        onpointerdown={(e) => dragStart(e, 'hue', reportHue)}
        onpointermove={(e) => dragMove(e, 'hue', reportHue)}
        onpointerup={(e) => dragEnd(e, 'hue')}
        onpointercancel={(e) => dragEnd(e, 'hue')}
        onmousedown={keepTextFocus}
        onkeydown={hueKey}
      >
        <span
          class="miref-colors-thumb"
          style:left={`${frac(spec.hue / 360) * 100}%`}
          style:background-color={rgbaCss(spec.hueRgba)}
        ></span>
      </div>
      <div class="miref-colors-channels">
        {#each channels as ch (ch)}
          {@const name = coreLabel(channelKeys[ch])}
          <div class="miref-colors-channel">
            {#if name}<span class="miref-colors-channel-name">{name}</span>{/if}
            <div
              class="miref-colors-bar is-channel"
              role="slider"
              tabindex="0"
              aria-label={name}
              aria-valuemin={0}
              aria-valuemax={255}
              aria-valuenow={spec.rgb[ch]}
              data-colors-part={`rgb:${ch}`}
              onpointerdown={(e) => dragStart(e, `rgb:${ch}`, reportChannel(ch))}
              onpointermove={(e) => dragMove(e, `rgb:${ch}`, reportChannel(ch))}
              onpointerup={(e) => dragEnd(e, `rgb:${ch}`)}
              onpointercancel={(e) => dragEnd(e, `rgb:${ch}`)}
              onmousedown={keepTextFocus}
              onkeydown={(e) => channelKey(e, ch)}
            >
              <span class="miref-colors-fill" style:width={`${(spec.rgb[ch] / 255) * 100}%`}></span>
              <span class="miref-colors-thumb" style:left={`${(spec.rgb[ch] / 255) * 100}%`}></span>
            </div>
            <span class="miref-colors-channel-val">{spec.rgb[ch]}</span>
          </div>
        {/each}
      </div>
    {/if}

    {#if widget.hexInput || widget.clearable}
      <div class="miref-colors-hex-row">
        {#if widget.hexInput}
          <span
            class="miref-colors-sample"
            class:is-clear={isClear}
            style:background-color={isClear || !spec ? (isClear ? null : safeColor(widget.value)) : rgbaCss(spec.currentRgba)}
          ></span>
          <input
            type="text"
            class="miref-input miref-colors-hex"
            spellcheck="false"
            autocomplete="off"
            maxlength={16}
            value={hexDraft}
            placeholder={widget.clearable ? (coreLabel('noFill') ?? HEX_PLACEHOLDER) : HEX_PLACEHOLDER}
            aria-label={widget.label || undefined}
            data-node-id={`${node.id}:hex`}
            onpointerdown={stopCanvasEvent}
            oninput={(e) => (hexDraft = (e.currentTarget as HTMLInputElement).value)}
            onkeydown={hexKey}
            onfocus={() => (hexFocused = true)}
            onblur={() => {
              hexFocused = false;
              commitHex();
            }}
          />
        {/if}
        {#if widget.clearable}
          {@const none = coreLabel('noFill')}
          <button
            type="button"
            class="miref-colors-none"
            class:is-chosen={isClear}
            aria-pressed={isClear}
            aria-label={none}
            data-colors-none={node.id}
            onpointerdown={handlePointerDown}
            onmousedown={keepTextFocus}
            onclick={() => emit(swatchId, '')}
          >
            <span class="miref-colors-checker" aria-hidden="true"></span>
            {#if none}<span>{none}</span>{/if}
          </button>
        {/if}
      </div>
    {/if}

    {#if widget.error}
      <span class="miref-field-error" role="alert">{widget.error}</span>
    {/if}
{/snippet}

<style>
  .miref-colors {
    pointer-events: auto;
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: 100%;
    min-width: 0;
  }
  .miref-colors-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: var(--ctl-h);
  }
  .miref-colors-label {
    color: var(--muted);
    font-size: var(--text-xs);
    font-weight: 500;
  }
  .miref-colors-head .miref-colors-label {
    color: var(--ink);
    font-size: var(--text-sm);
  }
  .miref-colors-well,
  .miref-colors-sample {
    flex: none;
    width: var(--ctl-sm);
    height: var(--ctl-sm);
    padding: 0;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-xs);
    cursor: pointer;
  }
  .miref-colors-sample {
    cursor: default;
  }
  .miref-colors-well.is-clear,
  .miref-colors-sample.is-clear,
  .miref-colors-checker {
    background-color: #fff;
    background-image: conic-gradient(#ccc 25%, #fff 0 50%, #ccc 0 75%, #fff 0);
    background-size: 8px 8px;
  }
  .miref-colors-swatches {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(22px, 1fr));
    gap: 5px;
  }
  .miref-colors-swatch {
    height: 22px;
    min-width: 22px;
    padding: 0;
    border: 1px solid var(--swatch-border);
    border-radius: var(--r-xs);
    cursor: pointer;
  }
  .miref-colors-swatch:hover {
    border-color: var(--ink-strong);
  }
  .miref-colors-swatch.is-chosen {
    border: 2px solid var(--accent);
  }
  .miref-colors-swatch:focus-visible,
  .miref-colors-sv:focus-visible,
  .miref-colors-bar:focus-visible,
  .miref-colors-well:focus-visible,
  .miref-colors-none:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .miref-colors-sv {
    position: relative;
    width: 100%;
    aspect-ratio: 3 / 2;
    max-height: 160px;
    border: 1px solid var(--swatch-border);
    border-radius: var(--r-sm);
    background:
      linear-gradient(to top, #000, transparent),
      linear-gradient(to right, #fff, var(--hue-color));
    touch-action: none;
    cursor: crosshair;
  }
  .miref-colors-sv-marker {
    position: absolute;
    width: 12px;
    height: 12px;
    border: 2px solid #fff;
    border-radius: 50%;
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.5);
    transform: translate(-50%, -50%);
    pointer-events: none;
  }
  .miref-colors-bar {
    position: relative;
    height: 12px;
    border-radius: var(--r-pill);
    touch-action: none;
    cursor: pointer;
  }
  .miref-colors-bar.is-hue {
    background: linear-gradient(to right, #f00, #ff0, #0f0, #0ff, #00f, #f0f, #f00);
  }
  .miref-colors-bar.is-channel {
    flex: 1;
    height: 6px;
    background: var(--slider-track-bg);
  }
  .miref-colors-fill {
    position: absolute;
    inset: 0 auto 0 0;
    border-radius: var(--r-pill);
    background: var(--accent);
    pointer-events: none;
  }
  .miref-colors-thumb {
    position: absolute;
    top: 50%;
    width: 14px;
    height: 14px;
    border: 2px solid #fff;
    border-radius: 50%;
    background: var(--ink-strong);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.4);
    transform: translate(-50%, -50%);
    pointer-events: none;
  }
  .miref-colors-channels {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .miref-colors-channel {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 20px;
  }
  .miref-colors-channel-name,
  .miref-colors-channel-val {
    flex: none;
    color: var(--muted);
    font-family: var(--font-mono);
    font-size: var(--text-xs);
    font-variant-numeric: tabular-nums;
  }
  .miref-colors-channel-val {
    min-width: 3ch;
    text-align: end;
  }
  .miref-colors-hex-row {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: var(--ctl-sm);
  }
  .miref-colors-hex {
    flex: 1;
    height: var(--ctl-sm);
    font-family: var(--font-mono);
  }
  .miref-colors-none {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: var(--ctl-sm);
    padding: 0 8px;
    border: 1px solid var(--line);
    border-radius: var(--r-xs);
    background: none;
    color: var(--ink);
    font: inherit;
    font-size: var(--text-xs);
    cursor: pointer;
  }
  .miref-colors-none.is-chosen {
    border-color: var(--accent-border);
  }
  .miref-colors-checker {
    width: 12px;
    height: 12px;
    border-radius: 2px;
  }
  :global(.miref-panels[data-touch='true']) .miref-colors-swatches {
    grid-template-columns: repeat(auto-fill, minmax(44px, 1fr));
  }
  :global(.miref-panels[data-touch='true']) .miref-colors-swatch,
  :global(.miref-panels[data-touch='true']) .miref-colors-well,
  :global(.miref-panels[data-touch='true']) .miref-colors-none,
  :global(.miref-panels[data-touch='true']) .miref-colors-hex {
    min-width: 44px;
    min-height: 44px;
  }
  :global(.miref-panels[data-touch='true']) .miref-colors-bar {
    height: 20px;
  }
  /* Taller invisible hit band so a finger finds the bar (44 px total). */
  :global(.miref-panels[data-touch='true']) .miref-colors-bar::before {
    content: '';
    position: absolute;
    inset: -12px 0;
  }
  :global(.miref-panels[data-touch='true']) .miref-colors-bar.is-channel {
    height: 12px;
  }
  :global(.miref-panels[data-touch='true']) .miref-colors-channel {
    min-height: 44px;
  }
</style>
