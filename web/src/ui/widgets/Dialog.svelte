<script lang="ts">
  import { onMount } from 'svelte';
  import type { DialogWidget, UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import NodeRenderer from '../NodeRenderer.svelte';
  import Icon from './Icon.svelte';

  let { node, widget, panel }: { node: UiNode; widget: DialogWidget; panel: string } = $props();
  const ctx = getUiContext();
  let dialogEl: HTMLDivElement | undefined = $state();
  let confirmEl: HTMLDivElement | undefined = $state();
  let confirmTrigger: HTMLElement | null = null;
  let hadConfirm = false;

  const split = $derived.by(() => {
    const kids = node.children;
    let end = kids.length;
    let footer: UiNode | null = null;
    if (end > 0 && (kids[end - 1].id.endsWith(':footer') || kids[end - 1].id.endsWith(':foot'))) {
      footer = kids[end - 1];
      end -= 1;
      if (end > 0 && kids[end - 1].widget.type === 'divider') {
        end -= 1;
      }
    }
    let confirm: UiNode | null = null;
    let back: UiNode | null = null;
    const body: UiNode[] = [];
    for (let i = 0; i < end; i++) {
      const child = kids[i];
      if (child.id === 'share:confirm') confirm = child;
      else if (child.id === 'settings:back') back = child;
      else body.push(child);
    }
    return { body, footer, confirm, back };
  });

  $effect(() => {
    const open = Boolean(split.confirm);
    if (open && !hadConfirm) {
      hadConfirm = true;
      const active = document.activeElement as HTMLElement | null;
      confirmTrigger = active && active !== document.body ? active : null;
      queueMicrotask(() => {
        const target =
          confirmEl?.querySelector<HTMLElement>('[data-node-id="share:confirm:cancel"]') ??
          confirmEl?.querySelector<HTMLElement>(
            'button:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])',
          ) ??
          confirmEl;
        target?.focus({ preventScroll: true });
      });
    } else if (!open && hadConfirm) {
      hadConfirm = false;
      const back = confirmTrigger;
      confirmTrigger = null;
      queueMicrotask(() => {
        if (back?.isConnected) back.focus({ preventScroll: true });
        else dialogEl?.focus({ preventScroll: true });
      });
    }
  });

  const settingsPage = $derived(split.body.find((child) => child.id.startsWith('settings:content:'))?.id);
  const settingsSubPage = $derived(Boolean(split.back));
  let previousSettingsPage: string | undefined;
  let wasSettingsSubPage = false;
  $effect(() => {
    if (!settingsPage) return;
    const dialog = dialogEl;
    if (!dialog) return;
    const previous = previousSettingsPage;
    const returning = wasSettingsSubPage && !settingsSubPage;
    const navigating = previous !== undefined && previous !== settingsPage && (settingsSubPage || wasSettingsSubPage);
    previousSettingsPage = settingsPage;
    wasSettingsSubPage = settingsSubPage;
    if (navigating && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
      const pane = dialog.querySelector('.miref-settings-pane > .miref-stack');
      pane?.animate(
        [{ transform: 'translateX(24px)', opacity: 0 }, { transform: 'none', opacity: 1 }],
        { duration: 180, easing: 'ease-out' },
      );
    }
    queueMicrotask(() => {
      if (navigating && settingsSubPage) {
        dialog.querySelector<HTMLElement>('[data-node-id="settings:back"]')?.focus({ preventScroll: true });
      } else if (!dialog.contains(document.activeElement)) {
        const target = returning && previous
          ? dialog.querySelector<HTMLElement>(`[data-node-id="settings:page:${CSS.escape(previous.slice('settings:content:'.length))}"]`)
          : null;
        (target ?? dialog).focus({ preventScroll: true });
      }
    });
  });

  // Focus moves into the dialog, so Escape reaches it without a click first; it goes back when the dialog closes.
  onMount(() => {
    const before = document.activeElement as HTMLElement | null;
    dialogEl?.focus({ preventScroll: true });
    return () => {
      if (before?.isConnected) before.focus({ preventScroll: true });
    };
  });

  function close(): void {
    ctx.emit(panel, node.id, null);
  }

  function handleBackdropClick(event: MouseEvent): void {
    if (event.target === event.currentTarget) {
      close();
    }
  }

  function focusables(): HTMLElement[] {
    if (!dialogEl) return [];
    const scope = dialogEl.querySelector<HTMLElement>('[data-node-id="share:confirm"]') ?? dialogEl;
    return Array.from(
      scope.querySelectorAll<HTMLElement>(
        'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])',
      ),
    ).filter((el) => el.offsetParent !== null);
  }

  function handleKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.stopPropagation();
      if (split.back) {
        event.preventDefault();
        ctx.emit(panel, split.back.id, null);
      }
      else close();
    } else if (event.key === 'Tab') {
      const scope = dialogEl?.querySelector<HTMLElement>('[data-node-id="share:confirm"]') ?? dialogEl;
      const list = focusables();
      if (list.length === 0) {
        event.preventDefault();
        return;
      }
      const first = list[0];
      const last = list[list.length - 1];
      const active = document.activeElement as HTMLElement | null;
      if (event.shiftKey) {
        if (!active || !scope?.contains(active) || active === first || active === scope) {
          event.preventDefault();
          last.focus();
        }
      } else if (!active || !scope?.contains(active) || active === last) {
        event.preventDefault();
        first.focus();
      }
    } else if (
      event.key === 'Enter' &&
      event.target === dialogEl &&
      !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey
    ) {
      // Enter on the dialog itself (a focused button clicks natively) takes the core's default, if it has one.
      if (ctx.uiKey?.(panel, node.id, event.key, event.code, 0, '')) {
        event.preventDefault();
        event.stopPropagation();
      }
    }
  }
</script>

<div
  class="miref-dialog-backdrop"
  role="presentation"
  onpointerdown={stopCanvasEvent}
  ontouchstart={stopCanvasEvent}
  onclick={handleBackdropClick}
  onkeydown={handleKeyDown}
>
  <div
    class="miref-dialog"
    role="dialog"
    aria-modal="true"
    aria-label={widget.title || undefined}
    tabindex="-1"
    data-node-id={node.id}
    bind:this={dialogEl}
  >
    <div class="miref-dialog-head" inert={split.confirm ? true : undefined}>
      {#if split.back}
        <NodeRenderer node={split.back} {panel} inRow={true} />
      {/if}
      <h2 class="miref-dialog-title">{widget.title}</h2>
      {#if node.id !== 'devices:online-off'}
        <button
          type="button"
          class="miref-icon-btn"
          aria-label={ctx.label?.('close') ?? (widget.title || undefined)}
          data-dialog-close={node.id}
          onpointerdown={stopCanvasEvent}
          onclick={close}
        >
          <Icon name="close.svg" size="sm" />
        </button>
      {/if}
    </div>
    <div class="miref-dialog-body" inert={split.confirm ? true : undefined}>
      {#each split.body as child (child.id)}
        {#if child.id === settingsPage}
          <div class="miref-settings-viewport">
            <div class="miref-settings-pane">
              <NodeRenderer node={child} {panel} inRow={false} />
            </div>
          </div>
        {:else}
          <NodeRenderer node={child} {panel} inRow={false} />
        {/if}
      {/each}
    </div>
    {#if split.footer}
      <div class="miref-dialog-foot" inert={split.confirm ? true : undefined}>
        <NodeRenderer node={split.footer} {panel} inRow={false} />
      </div>
    {/if}
    {#if split.confirm}
      <div
        class="miref-dialog-confirm-layer"
        role="presentation"
        onpointerdown={stopCanvasEvent}
        onclick={(event) => event.stopPropagation()}
      >
        <div
          class="miref-dialog-confirm-card"
          role="alertdialog"
          aria-modal="true"
          tabindex="-1"
          bind:this={confirmEl}
        >
          <NodeRenderer node={split.confirm} {panel} inRow={false} />
        </div>
      </div>
    {/if}
  </div>
</div>
