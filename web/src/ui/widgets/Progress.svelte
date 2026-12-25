<script lang="ts">
  import type { ProgressWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: ProgressWidget } = $props();
</script>

<div class="miref-progress" class:is-moving={widget.percent == null} role="progressbar" aria-valuemin="0" aria-valuemax="100"
  aria-valuenow={widget.percent ?? undefined} data-node-id={node.id}>
  <span style:width={widget.percent == null ? undefined : `${widget.percent}%`}></span>
</div>

<style>
  .miref-progress { position: relative; flex: none; width: 100%; height: 3px; border-radius: 2px; overflow: hidden; background: var(--line-strong); }
  span { position: absolute; inset: 0 auto 0 0; border-radius: 2px; background: var(--accent); transition: width 0.2s linear; }
  .is-moving span { width: 40%; animation: miref-progress 1.4s linear infinite; }
  @keyframes miref-progress { from { transform: translateX(-100%); } to { transform: translateX(250%); } }
  @media (prefers-reduced-motion: reduce) { span { transition: none; } .is-moving span { left: 30%; animation: none; } }
</style>
