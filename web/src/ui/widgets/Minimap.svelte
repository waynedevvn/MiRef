<script lang="ts">
  import type { MinimapModel, UiNode } from '../types';
  import { getUiContext } from '../context';

  let { node, data, panel }: { node: UiNode; data: string; panel: string } = $props();
  const ctx = getUiContext();

  let boxEl = $state<HTMLDivElement | null>(null);
  let dragging = $state(false);

  const model = $derived.by((): MinimapModel | null => {
    try {
      const parsed = JSON.parse(data) as MinimapModel;
      if (typeof parsed?.width === 'number' && typeof parsed?.height === 'number' && Array.isArray(parsed.items)) {
        return parsed;
      }
      return null;
    } catch {
      return null;
    }
  });

  function emitPoint(clientX: number, clientY: number): void {
    if (!boxEl) return;
    const rect = boxEl.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const nx = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const ny = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    ctx.emit(panel, node.id, [nx, ny]);
  }

  function handlePointerDown(event: PointerEvent): void {
    event.stopPropagation();
    dragging = true;
    (event.currentTarget as HTMLElement).setPointerCapture?.(event.pointerId);
    emitPoint(event.clientX, event.clientY);
  }

  function handlePointerMove(event: PointerEvent): void {
    if (!dragging) return;
    event.stopPropagation();
    emitPoint(event.clientX, event.clientY);
  }

  function handlePointerUp(event: PointerEvent): void {
    if (!dragging) return;
    event.stopPropagation();
    dragging = false;
    (event.currentTarget as HTMLElement).releasePointerCapture?.(event.pointerId);
  }
</script>

{#if model}
  <div
    bind:this={boxEl}
    class="miref-minimap"
    class:is-dragging={dragging}
    role="presentation"
    data-node-id={node.id}
    style:width={`${model.width}px`}
    style:height={`${model.height}px`}
    onpointerdown={handlePointerDown}
    onpointermove={handlePointerMove}
    onpointerup={handlePointerUp}
    onpointercancel={handlePointerUp}
    onwheel={(e) => e.stopPropagation()}
  >
    <svg viewBox={`0 0 ${model.width} ${model.height}`} aria-hidden="true">
      {#each model.items as item, idx (idx)}
        {@const rw = Math.max(1.5, item.rect[2])}
        {@const rh = Math.max(1.5, item.rect[3])}
        {#if item.round}
          <ellipse
            cx={item.rect[0] + rw / 2}
            cy={item.rect[1] + rh / 2}
            rx={rw / 2}
            ry={rh / 2}
            fill={item.outline ? 'none' : (item.fill ?? 'var(--subtle)')}
            fill-opacity={item.outline || item.fill ? 1 : 0.55}
            stroke={item.outline ? 'var(--line-strong)' : 'none'}
            stroke-width={item.outline ? 1 : 0}
          />
        {:else}
          <rect
            x={item.rect[0]}
            y={item.rect[1]}
            width={rw}
            height={rh}
            rx="1"
            fill={item.outline ? 'none' : (item.fill ?? 'var(--subtle)')}
            fill-opacity={item.outline || item.fill ? 1 : 0.55}
            stroke={item.outline ? 'var(--line-strong)' : 'none'}
            stroke-width={item.outline ? 1 : 0}
          />
        {/if}
      {/each}
      {#if model.viewport}
        {@const vw = Math.max(6, model.viewport[2])}
        {@const vh = Math.max(6, model.viewport[3])}
        {@const vcx = model.viewport[0] + model.viewport[2] / 2}
        {@const vcy = model.viewport[1] + model.viewport[3] / 2}
        <rect
          x={vcx - vw / 2}
          y={vcy - vh / 2}
          width={vw}
          height={vh}
          rx="2"
          fill="var(--accent-soft)"
          stroke="var(--accent)"
          stroke-width="1.5"
        />
      {/if}
    </svg>
  </div>
{/if}
