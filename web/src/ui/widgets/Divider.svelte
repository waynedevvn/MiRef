<script lang="ts">
  import type { UiNode } from '../types';

  let { node, inRow = false }: { node: UiNode; inRow?: boolean } = $props();
</script>

<div
  class="miref-divider"
  class:is-vertical={inRow}
  class:is-horizontal={!inRow}
  role="separator"
  aria-orientation={inRow ? 'vertical' : 'horizontal'}
  data-node-id={node.id}
></div>
