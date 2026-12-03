<script lang="ts">
  import { fieldIsLive, type FieldWidget, type UiNode } from '../types';
  import { getUiContext, stopCanvasEvent } from '../context';
  import { forwardUiKey } from './focus';

  let { node, widget, panel }: { node: UiNode; widget: FieldWidget; panel: string } = $props();
  const ctx = getUiContext();

  let draft = $state('');
  let focused = $state(false);
  let lastCommitted = $state('');

  $effect(() => {
    const incoming = widget.value;
    if (!focused) {
      draft = incoming;
      lastCommitted = incoming;
    } else if (incoming === '') {
      // The core emptied the field while it kept focus: it just posted the comment, so the box
      // must empty too instead of keeping the text that was sent.
      draft = '';
      lastCommitted = '';
    }
  });

  function commit(): void {
    if (widget.disabled) return;
    if (draft !== lastCommitted) {
      lastCommitted = draft;
      ctx.emit(panel, node.id, draft);
    }
  }

  function handleInput(event: Event): void {
    const target = event.currentTarget as HTMLInputElement;
    draft = target.value;
    if (fieldIsLive(node.id) && !widget.disabled) {
      lastCommitted = draft;
      ctx.emit(panel, node.id, draft);
    }
  }

  function handleKeyDown(event: KeyboardEvent): void {
    event.stopPropagation();
    if (!widget.disabled && forwardUiKey(ctx.uiKey, panel, node.id, event, draft)) {
      // The core took the key with the draft (submit, cancel, move focus): blur must not send it again.
      if (event.key !== 'Escape') lastCommitted = draft;
      else draft = lastCommitted = widget.value;
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      commit();
    } else if (event.key === 'Escape') {
      draft = widget.value;
      lastCommitted = widget.value;
      (event.currentTarget as HTMLInputElement).blur();
    }
  }

  function handleFocus(): void {
    focused = true;
  }

  function handleBlur(): void {
    focused = false;
    commit();
  }
</script>

<div class="miref-field" data-node-id={node.id}>
  {#if widget.label}
    <label class="miref-field-label" for={`field-${node.id}`}>{widget.label}</label>
  {/if}
  <input
    id={`field-${node.id}`}
    type={node.id === 'share:password:input' || /^share:rlink:(view|comment|edit):password$/.test(node.id) ? 'password' : 'text'}
    class="miref-input"
    value={draft}
    placeholder={widget.placeholder || undefined}
    maxlength={widget.maxLen > 0 ? widget.maxLen : undefined}
    disabled={widget.disabled}
    aria-label={widget.label || widget.placeholder || undefined}
    onpointerdown={stopCanvasEvent}
    oninput={handleInput}
    onkeydown={handleKeyDown}
    onfocus={handleFocus}
    onblur={handleBlur}
  />
  {#if widget.error}
    <span class="miref-field-error" role="alert">{widget.error}</span>
  {/if}
</div>
