<script lang="ts">
  // Test host: draws one panel tree per entry with the real NodeRenderer, records App.ui / App.uiKey.
  import { NodeRenderer } from '../../../src/ui';
  import { setUiContext, warnUnknownOnce } from '../../../src/ui/context';
  import type { UiNode, UiValue } from '../../../src/ui/types';
  import type { Readable } from 'svelte/store';

  let {
    panels,
    touch = false,
    onUi,
    onUiKey,
  }: {
    panels: Readable<Record<string, UiNode>>;
    touch?: boolean;
    onUi: (panel: string, id: string, value: UiValue) => void;
    onUiKey: (panel: string, id: string, key: string, code: string, mods: number, text: string) => boolean;
  } = $props();

  setUiContext({
    emit: (panel, id, value) => onUi(panel, id, value),
    isTouch: () => touch,
    iconBase: () => '/icons/',
    warnUnknown: warnUnknownOnce,
    label: (key) => ({ close: 'Close', decrease: 'Decrease', increase: 'Increase' } as Record<string, string>)[key],
    uiKey: (...a) => onUiKey(...a),
  });
</script>

<div class="miref-panels" data-touch={touch ? 'true' : 'false'}>
  {#each Object.entries($panels) as [name, tree] (name)}
    <div class="widget-test-slot" data-panel={name}>
      <NodeRenderer node={tree} panel={name} />
    </div>
  {/each}
</div>

<style>
  .widget-test-slot {
    pointer-events: auto;
    position: relative;
    width: 380px;
    margin: 8px;
  }
</style>
