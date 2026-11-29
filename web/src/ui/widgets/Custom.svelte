<script lang="ts">
  import type { CustomWidget, UiNode } from '../types';
  import { fillLabel, getUiContext, stopCanvasEvent } from '../context';
  import { forwardUiKey } from './focus';
  import Minimap from './Minimap.svelte';

  let {
    node,
    widget,
    panel,
    position,
  }: { node: UiNode; widget: CustomWidget; panel: string; position?: { index: number; count: number } } = $props();
  const ctx = getUiContext();
  const dotLabel = $derived(
    position ? fillLabel(ctx.label?.('slideOf'), { current: position.index + 1, total: position.count }) : undefined
  );

  const slideDotActive = $derived(widget.kind === 'slide-dot' && widget.data === 'true');
  const levelKeys = ['levels_black', 'levels_mid', 'levels_white'] as const;
  type Level = (typeof levelKeys)[number];
  type Histogram = Record<Level, number> & { bars: number[]; labels: string[] };
  const histogram = $derived.by((): Histogram | null => {
    if (widget.kind !== 'adjust-histogram') return null;
    try {
      const data: Histogram = JSON.parse(widget.data);
      return Array.isArray(data.bars) && data.labels?.length === 3
        && levelKeys.every((level) => Number.isFinite(data[level])) ? data : null;
    } catch {
      return null;
    }
  });
  const crowded = $derived(histogram !== null && (
    histogram.levels_mid - histogram.levels_black < 0.07
    || histogram.levels_white - histogram.levels_mid < 0.07
  ));
  let plot = $state<HTMLDivElement>();
  let drag: { pointer: number; level: Level; left: number; width: number } | null = null;
  const countdownPct = $derived.by(() => {
    if (widget.kind !== 'slide-countdown') return 0;
    const v = Number(widget.data);
    return Number.isFinite(v) ? Math.max(0, Math.min(1, v)) * 100 : 0;
  });

  $effect(() => {
    if (!['minimap', 'slide-dot', 'slide-countdown', 'adjust-histogram'].includes(widget.kind)) {
      ctx.warnUnknown(`custom:${widget.kind}`);
    }
  });

  function clickDot(): void {
    ctx.emit(panel, node.id, null);
  }

  function emitLevel(level: Level, value: number | null): void {
    ctx.emit(panel, `${node.id}:${level}`, value);
  }

  /** Same handle intervals as `ref_core::ui::AdjustHistogram::handle_range`, so the DOM value never runs ahead. */
  function clampLevel(level: Level, value: number): number {
    const h = histogram;
    if (!h) return value;
    const span = Math.max(h.levels_white - h.levels_black, 0.001);
    const [low, high] =
      level === 'levels_black'
        ? [0, Math.max(h.levels_white - 0.01, 0)]
        : level === 'levels_mid'
          ? [h.levels_black + 0.05 * span, h.levels_white - 0.05 * span]
          : [Math.min(h.levels_black + 0.01, 1), 1];
    return Math.min(Math.max(value, Math.min(low, high)), Math.max(low, high));
  }

  function onLevelInput(event: Event, level: Level): void {
    const input = event.currentTarget as HTMLInputElement;
    const next = clampLevel(level, input.valueAsNumber);
    // A clamped nudge (e.g. Black against White) must reset the native range, or the next
    // key press starts from a DOM value the model never accepted.
    if (input.value !== String(next)) input.value = String(next);
    emitLevel(level, next);
  }

  function onLevelKey(event: KeyboardEvent, level: Level): void {
    if (!event.defaultPrevented && forwardUiKey(ctx.uiKey, panel, `${node.id}:${level}`, event, '', null)) {
      event.stopPropagation();
    }
  }

  function startLevel(event: PointerEvent, level: Level, position: number): void {
    if (event.button !== 0 || drag || !plot) return;
    event.stopPropagation();
    event.preventDefault();
    const { width } = plot.getBoundingClientRect();
    if (width <= 0) return;
    const grip = event.currentTarget as HTMLInputElement;
    grip.focus({ preventScroll: true });
    grip.setPointerCapture(event.pointerId);
    drag = { pointer: event.pointerId, level, left: event.clientX - position * width, width };
  }

  function moveLevel(event: PointerEvent): void {
    if (drag?.pointer !== event.pointerId) return;
    event.stopPropagation();
    const raw = Math.max(0, Math.min(1, (event.clientX - drag.left) / drag.width));
    emitLevel(drag.level, clampLevel(drag.level, raw));
  }

  function finishLevel(event: PointerEvent): void {
    if (drag?.pointer !== event.pointerId) return;
    event.stopPropagation();
    const { level } = drag;
    drag = null;
    emitLevel(level, null);
  }
</script>

{#if widget.kind === 'minimap'}
  <Minimap {node} data={widget.data} {panel} />
{:else if widget.kind === 'slide-dot'}
  <button
    type="button"
    class="miref-slide-dot"
    class:is-active={slideDotActive}
    aria-label={dotLabel}
    aria-pressed={slideDotActive}
    data-node-id={node.id}
    onpointerdown={stopCanvasEvent}
    onclick={clickDot}
  >
    <span class="miref-slide-dot-pill"></span>
  </button>
{:else if widget.kind === 'slide-countdown'}
  <div class="miref-slide-countdown" data-node-id={node.id} style:width={`${countdownPct}%`}></div>
{:else if histogram}
  {@const data = histogram}
  <div class="adjust-histogram" data-node-id={node.id}>
    <div class="plot" bind:this={plot} aria-hidden="true">
      {#each data.bars as bar}
        <span style:height={`${bar}%`}></span>
      {/each}
    </div>
    <div class="levels" class:crowded>
      {#each levelKeys as level, i (level)}
        <label class="level" style:left={`${data[level] * 100}%`} style:--handle={i}>
          <span class="grip"></span>
          <input
            type="range"
            min="0"
            max="1"
            step="0.01"
            value={data[level]}
            aria-label={data.labels[i]}
            data-node-id={`${node.id}:${level}`}
            onpointerdown={(event) => startLevel(event, level, data[level])}
            onpointermove={moveLevel}
            onpointerup={finishLevel}
            onpointercancel={finishLevel}
            onlostpointercapture={finishLevel}
            onkeydown={(event) => onLevelKey(event, level)}
            oninput={(event) => onLevelInput(event, level)}
            onchange={() => emitLevel(level, null)}
          />
        </label>
      {/each}
    </div>
  </div>
{/if}

<style>
  .adjust-histogram {
    padding-inline: 8px;
  }
  .plot {
    display: flex;
    align-items: end;
    height: 94px;
    background: #bac0c8;
    outline: 1px solid #e0e5ec;
  }
  .plot span {
    flex: 1 1 0;
    background: #4c5f7f;
  }
  .levels {
    position: relative;
    height: 24px;
  }
  .levels.crowded {
    height: 56px;
  }
  .level {
    position: absolute;
    width: 24px;
    height: 24px;
    transform: translateX(-50%);
  }
  .crowded .level {
    top: calc(var(--handle) * 16px);
  }
  .grip {
    position: absolute;
    inset: 2px 5px 5px;
    background: var(--ink-strong);
    clip-path: polygon(50% 0, 100% 53%, 100% 100%, 0 100%, 0 53%);
  }
  .grip::after {
    content: '';
    position: absolute;
    inset: auto 2px 2px;
    height: 3px;
    background: #24282d;
  }
  .level:nth-child(2) .grip::after {
    background: #7d8288;
  }
  .level:nth-child(3) .grip::after {
    background: #e9edf0;
  }
  .level:has(input:focus-visible) {
    outline: 1px solid var(--accent);
    border-radius: 3px;
  }
  .level input {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    margin: 0;
    opacity: 0;
    cursor: ew-resize;
    touch-action: none;
  }
</style>
