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
</script>

<div class="miref-stepper" role="group" aria-label={widget.label || undefined} data-node-id={node.id}>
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
  <span class="miref-stepper-val">{widget.value}</span>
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
