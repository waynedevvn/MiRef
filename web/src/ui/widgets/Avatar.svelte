<script lang="ts">
  import type { AvatarWidget, UiNode } from '../types';
  import { peerColorVar } from '../context';

  let { node, widget }: { node: UiNode; widget: AvatarWidget } = $props();
  let imgFailed = $state(false);
  $effect(() => {
    void widget.image;
    imgFailed = false;
  });
</script>

<span class="miref-avatar-wrap" data-node-id={node.id}>
  <span
    class="miref-avatar"
    class:is-medium={widget.medium}
    style:background-color={peerColorVar(widget.peerIndex)}
  >
    {#if widget.image && !imgFailed}
      <img class="miref-avatar-img" src={widget.image} alt="" onerror={() => { imgFailed = true; }} />
    {:else}
      {widget.initials}
    {/if}
  </span>
  {#if widget.online !== null}
    <span class="miref-presence-dot" class:is-online={widget.online}></span>
  {/if}
</span>
