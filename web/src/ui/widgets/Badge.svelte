<script lang="ts">
  import type { BadgeWidget, UiNode } from '../types';
  import { badgePeerColor, badgeToneClass } from '../context';
  import Icon from './Icon.svelte';

  let { node, widget }: { node: UiNode; widget: BadgeWidget } = $props();
  const toneClass = $derived(badgeToneClass(widget.tone));
  const peerColor = $derived(badgePeerColor(widget.tone));
  const iconOnly = $derived(!widget.label && Boolean(widget.icon));
</script>

<span
  class={`miref-badge ${toneClass}`}
  class:is-icon-only={iconOnly}
  data-node-id={node.id}
>
  {#if widget.dot}
    <span class="miref-badge-dot" style:background-color={peerColor ?? undefined}></span>
  {/if}
  {#if widget.icon}
    <Icon name={widget.icon} size="sm" />
  {/if}
  {#if widget.label}
    <span>{widget.label}</span>
  {/if}
</span>
