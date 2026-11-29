<script lang="ts">
  import type { BrandWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: BrandWidget } = $props();
</script>

<span class="miref-brand" data-node-id={node.id} aria-hidden="true">
  {#if widget.kind === 'mark'}
    <svg class="miref-brand-mark" viewBox="0 0 256 256">
      <rect x="1.5" y="1.5" width="253" height="253" rx="56" fill="#1e242d" stroke="#36404e" stroke-width="2.5" />
      <rect x="40" y="68.94" width="20.08" height="118.12" rx="2.41" fill="#eef1f5" />
      <rect x="123.87" y="68.94" width="20.08" height="118.12" rx="2.41" fill="#eef1f5" />
      <rect x="57.72" y="68.94" width="22.44" height="42.52" rx="2.41" fill="#eef1f5" />
      <rect x="103.79" y="68.94" width="22.44" height="42.52" rx="2.41" fill="#eef1f5" />
      <rect x="77.8" y="97.29" width="28.35" height="40.16" rx="2.41" fill="#eef1f5" />
      <rect x="123.87" y="68.94" width="20.08" height="118.12" rx="2.41" fill="var(--accent, #7c9cff)" />
      <rect x="123.87" y="68.94" width="87.41" height="19.49" rx="2.41" fill="var(--accent, #7c9cff)" />
      <rect x="191.19" y="68.94" width="20.08" height="54.34" rx="2.41" fill="var(--accent, #7c9cff)" />
      <rect x="123.87" y="118.55" width="77.96" height="19.49" rx="2.41" fill="var(--accent, #7c9cff)" />
      <rect x="186.47" y="133.91" width="20.08" height="23.62" rx="2.41" fill="var(--accent, #7c9cff)" />
      <rect x="195.92" y="146.9" width="20.08" height="40.16" rx="2.41" fill="var(--accent, #7c9cff)" />
    </svg>
  {:else}
    <svg class="miref-brand-wordmark" viewBox="0 0 326 96">
      <g transform="translate(4 4) scale(0.34375)">
        <rect x="1.5" y="1.5" width="253" height="253" rx="56" fill="#1e242d" stroke="#36404e" stroke-width="2.5" />
        <rect x="40" y="68.94" width="20.08" height="118.12" rx="2.41" fill="#eef1f5" />
        <rect x="123.87" y="68.94" width="20.08" height="118.12" rx="2.41" fill="#eef1f5" />
        <rect x="57.72" y="68.94" width="22.44" height="42.52" rx="2.41" fill="#eef1f5" />
        <rect x="103.79" y="68.94" width="22.44" height="42.52" rx="2.41" fill="#eef1f5" />
        <rect x="77.8" y="97.29" width="28.35" height="40.16" rx="2.41" fill="#eef1f5" />
        <rect x="123.87" y="68.94" width="20.08" height="118.12" rx="2.41" fill="var(--accent, #7c9cff)" />
        <rect x="123.87" y="68.94" width="87.41" height="19.49" rx="2.41" fill="var(--accent, #7c9cff)" />
        <rect x="191.19" y="68.94" width="20.08" height="54.34" rx="2.41" fill="var(--accent, #7c9cff)" />
        <rect x="123.87" y="118.55" width="77.96" height="19.49" rx="2.41" fill="var(--accent, #7c9cff)" />
        <rect x="186.47" y="133.91" width="20.08" height="23.62" rx="2.41" fill="var(--accent, #7c9cff)" />
        <rect x="195.92" y="146.9" width="20.08" height="40.16" rx="2.41" fill="var(--accent, #7c9cff)" />
      </g>
      <g>
        <rect x="114" y="21" width="9.18" height="54" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="152.34" y="21" width="9.18" height="54" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="122.1" y="21" width="10.26" height="19.44" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="143.16" y="21" width="10.26" height="19.44" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="131.28" y="33.96" width="12.96" height="18.36" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="171.24" y="21" width="9.45" height="9.18" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="171.24" y="36.66" width="9.45" height="38.34" rx="1.1" fill="var(--ink-strong, #eef1f5)" />
        <rect x="190.68" y="21" width="9.18" height="54" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="190.68" y="21" width="39.96" height="8.91" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="221.46" y="21" width="9.18" height="24.84" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="190.68" y="43.68" width="35.64" height="8.91" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="219.3" y="50.7" width="9.18" height="10.8" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="223.62" y="56.64" width="9.18" height="18.36" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="241.98" y="36.66" width="34.56" height="8.37" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="241.98" y="36.66" width="9.18" height="38.34" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="267.36" y="36.66" width="9.18" height="22.14" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="241.98" y="51.78" width="34.56" height="7.83" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="241.98" y="66.63" width="34.56" height="8.37" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="291.12" y="21" width="9.18" height="54" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="291.12" y="21" width="21.6" height="8.64" rx="1.1" fill="var(--accent, #7c9cff)" />
        <rect x="284.1" y="37.2" width="23.76" height="8.37" rx="1.1" fill="var(--accent, #7c9cff)" />
      </g>
    </svg>
  {/if}
</span>
