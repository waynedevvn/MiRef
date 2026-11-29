<script lang="ts">
  import type { TextWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: TextWidget } = $props();
</script>

<span
  class="miref-text"
  class:tone-muted={widget.tone === 'muted'}
  class:tone-error={widget.tone === 'error'}
  data-node-id={node.id}
>{widget.text}</span>
