<script lang="ts">
  import type { SliderWidget, UiNode } from '../types';
  import { getUiContext } from '../context';

  let { node, widget, panel }: { node: UiNode; widget: SliderWidget; panel: string } = $props();
  const ctx = getUiContext();

  let pointer = $state<number | null>(null);
  let localValue = $state(0);
  let trackEl = $state<HTMLDivElement | null>(null);

  $effect(() => {
    if (pointer === null) {
      localValue = widget.value;
    }
  });

  const span = $derived(Math.max(1e-6, widget.max - widget.min));
  const pct = $derived(Math.max(0, Math.min(100, ((localValue - widget.min) / span) * 100)));
  const adjust = $derived(node.id.startsWith('sel:adjust:') || node.id.startsWith('properties:adjust:'));

  function updateFromClientX(clientX: number): void {
    if (!trackEl || widget.disabled) return;
    const rect = trackEl.getBoundingClientRect();
    if (rect.width <= 0) return;
    const frac = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const next = widget.min + frac * (widget.max - widget.min);
    localValue = next;
    ctx.emit(panel, node.id, next);
  }

  function handlePointerDown(event: PointerEvent): void {
    event.stopPropagation();
    if (widget.disabled || pointer !== null || event.button !== 0) return;
    pointer = event.pointerId;
    const control = event.currentTarget as HTMLElement;
    if (node.id === 'player:seek') control.querySelector('input')?.focus({ preventScroll: true });
    control.setPointerCapture?.(event.pointerId);
    updateFromClientX(event.clientX);
  }

  function handlePointerMove(event: PointerEvent): void {
    if (pointer !== event.pointerId || widget.disabled) return;
    event.stopPropagation();
    updateFromClientX(event.clientX);
  }

  function handlePointerUp(event: PointerEvent): void {
    if (pointer !== event.pointerId) return;
    event.stopPropagation();
    pointer = null;
    ctx.emit(panel, node.id, null);
  }

  function handleInput(event: Event): void {
    if (widget.disabled) return;
    const next = Number((event.currentTarget as HTMLInputElement).value);
    if (!Number.isFinite(next)) return;
    localValue = next;
    ctx.emit(panel, node.id, next);
  }

  function handleChange(): void {
    if (!widget.disabled) ctx.emit(panel, node.id, null);
  }
</script>

<div class="miref-slider-row" data-node-id={node.id}>
  {#if widget.label && (adjust || widget.display)}
    <span class="miref-slider-label">{widget.label}</span>
  {/if}
  <div
    bind:this={trackEl}
    class="miref-slider-control"
    class:is-disabled={widget.disabled}
    role="presentation"
    onpointerdown={handlePointerDown}
    onpointermove={handlePointerMove}
    onpointerup={handlePointerUp}
    onpointercancel={handlePointerUp}
    onlostpointercapture={handlePointerUp}
  >
    <div class="miref-slider-track">
      <div class="miref-slider-fill" style:width={`${pct}%`}></div>
      <div class="miref-slider-thumb" style:left={`${pct}%`}></div>
    </div>
    <input
      type="range"
      class="miref-slider-native"
      min={widget.min}
      max={widget.max}
      step={span / 100}
      value={localValue}
      disabled={widget.disabled}
      aria-label={widget.label || undefined}
      oninput={handleInput}
      onchange={handleChange}
    />
  </div>
  {#if widget.display}
    <span class="miref-slider-display">{widget.display}</span>
  {/if}
</div>
