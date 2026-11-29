<script lang="ts">
  import type { AvatarStackWidget, UiNode } from '../types';
  import { getUiContext, peerColorVar, stopCanvasEvent } from '../context';

  const MAX_VISIBLE = 5;

  let { node, widget, panel }: { node: UiNode; widget: AvatarStackWidget; panel: string } = $props();
  const ctx = getUiContext();
  let failedImages = $state<Record<string, boolean>>({});
  const visible = $derived(widget.members.slice(0, MAX_VISIBLE));
  const overflow = $derived(
    widget.members.length > MAX_VISIBLE ? `+${widget.members.length - MAX_VISIBLE}` : ''
  );

  function selectPeer(peerId: string): void {
    if (!peerId) return;
    ctx.emit(panel, node.id, peerId);
  }
</script>

<div class="miref-avatar-stack" data-node-id={node.id}>
  {#each visible as member, idx (member.id || idx)}
    {#if member.id}
      <span class="miref-tooltip-anchor">
        <button
          type="button"
          class="miref-avatar-stack-btn"
          class:is-active={member.active}
          aria-label={member.name || member.initials}
          aria-pressed={member.active}
          onpointerdown={stopCanvasEvent}
          onclick={() => selectPeer(member.id)}
        >
          <span class="miref-avatar-wrap">
            <span
              class="miref-avatar"
              style:background-color={peerColorVar(member.peerIndex)}
            >
              {#if member.image && !failedImages[member.image]}
                <img
                  class="miref-avatar-img"
                  src={member.image}
                  alt=""
                  onerror={() => { if (member.image) failedImages[member.image] = true; }}
                />
              {:else}
                {member.initials}
              {/if}
            </span>
            {#if member.online !== null}
              <span class="miref-presence-dot" class:is-online={member.online}></span>
            {/if}
          </span>
        </button>
        {#if !ctx.isTouch() && member.name}
          <span class="miref-tooltip miref-tooltip-floating" role="tooltip">{member.name}</span>
        {/if}
      </span>
    {:else if member.initials.startsWith('+')}
      <!-- The core's "+N" chip for faces it did not list (phone top bar). -->
      <span class="miref-avatar-stack-static" role="img" aria-label={member.name || member.initials}>
        <span class="miref-avatar is-overflow">{member.initials}</span>
      </span>
    {:else}
      <span class="miref-avatar-stack-static">
        <span class="miref-avatar-wrap">
          <span
            class="miref-avatar"
            style:background-color={peerColorVar(member.peerIndex)}
          >
            {#if member.image && !failedImages[member.image]}
              <img
                class="miref-avatar-img"
                src={member.image}
                alt=""
                onerror={() => { if (member.image) failedImages[member.image] = true; }}
              />
            {:else}
              {member.initials}
            {/if}
          </span>
          {#if member.online !== null}
            <span class="miref-presence-dot" class:is-online={member.online}></span>
          {/if}
        </span>
      </span>
    {/if}
  {/each}
  {#if overflow}
    <span class="miref-avatar-stack-static">
      <span class="miref-avatar is-overflow">{overflow}</span>
    </span>
  {/if}
</div>
