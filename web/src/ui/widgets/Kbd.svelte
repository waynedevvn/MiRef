<script lang="ts">
  import type { KbdWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: KbdWidget } = $props();
</script>

<kbd class="miref-kbd" class:is-boxed={widget.boxed} data-node-id={node.id}>{widget.keys}</kbd>
