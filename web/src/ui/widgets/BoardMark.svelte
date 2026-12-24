<script lang="ts">
  import type { BoardMarkWidget, UiNode } from '../types';

  let { node, widget }: { node: UiNode; widget: BoardMarkWidget } = $props();
</script>

<svg class="miref-board-mark is-{widget.state}" width="80" height="64" viewBox="0 0 80 64" fill="none" aria-hidden="true" data-node-id={node.id}>
  <rect class="frame" x="5" y="3" width="66" height="50" rx="9" />
  <rect class="tile" x="13" y="11" width="22" height="34" rx="3" fill="var(--peer-2)" />
  <rect class="tile" x="39" y="11" width="24" height="15" rx="3" fill="var(--peer-1)" />
  <rect class="tile" x="39" y="30" width="24" height="15" rx="3" fill="var(--peer-4)" />
  {#if widget.state !== 'opening'}
    <circle class="gap" cx="67" cy="52" r="12.5" />
    <circle class="badge" cx="67" cy="52" r="10" />
    <g class="sign" stroke-width="2" stroke-linecap="round">
      {#if widget.state === 'locked'}
        <rect class="solid" x="62.5" y="51" width="9" height="6.5" rx="1.5" stroke="none" />
        <path d="M64.3 51v-1.6a2.7 2.7 0 0 1 5.4 0V51" />
      {:else if widget.state === 'waiting'}
        <path d="M67 47.5V52l3 2" />
      {:else if widget.state === 'problem'}
        <path d="M67 47v5.5M67 56.5v.01" />
      {:else}
        <path d="M63.5 52h7" />
      {/if}
    </g>
  {/if}
</svg>

<style>
  .miref-board-mark { display: block; flex: none; }
  .frame { fill: var(--well-bg); stroke: var(--line-strong); stroke-width: 1.5; }
  .gap { fill: var(--island-solid); }
  .badge { fill: var(--warn); }
  .sign { stroke: var(--avatar-ink); }
  .solid { fill: var(--avatar-ink); }
  .is-locked .badge { fill: var(--peer-0); }
  .is-ended .badge { fill: var(--muted); }
  .is-locked .tile, .is-waiting .tile, .is-problem .tile { opacity: 0.55; }
  .is-ended .tile { fill: var(--subtle); opacity: 0.45; }
  .is-opening .tile { animation: miref-tile 1.6s ease-in-out infinite; }
  .is-opening .tile:nth-of-type(3) { animation-delay: 0.2s; }
  .is-opening .tile:nth-of-type(4) { animation-delay: 0.4s; }
  @keyframes miref-tile { 0%, 100% { opacity: 0.25; } 40% { opacity: 1; } }
  @media (prefers-reduced-motion: reduce) { .is-opening .tile { animation: none; } }
</style>
