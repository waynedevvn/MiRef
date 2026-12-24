<script lang="ts">
  import type { TextStyledWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: TextStyledWidget } = $props();
</script>

<span
  class="miref-text"
  class:tone-muted={widget.tone === 'muted'}
  class:tone-error={widget.tone === 'error'}
  class:style-captionWrap={widget.style === 'captionWrap'}
  class:style-tabularValue={widget.style === 'tabularValue'}
  class:style-code={widget.style === 'code'}
  data-node-id={node.id}
>{widget.text}</span>
