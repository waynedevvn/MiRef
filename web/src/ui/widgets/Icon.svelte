<script lang="ts">
  import { getUiContext, iconUrl } from '../context';

  let { name, size = 'md' }: { name: string; size?: 'xs' | 'sm' | 'md' } = $props();
  const ctx = getUiContext();
  // Reaction stickers are `sticker:<key>`: the core's own vector artwork, which the web shell has no asset for yet,
  // so the generic tool glyph stands in (the desktop shell draws the real sticker).
  const asset = $derived(name.startsWith('sticker:') ? 'tool-sticker.svg' : name);
  const style = $derived(`--icon-url: url("${iconUrl(ctx.iconBase(), asset)}")`);
</script>

<span
  class="miref-icon"
  class:is-sm={size === 'sm'}
  class:is-xs={size === 'xs'}
  class:is-spinning={asset === 'spinner.svg'}
  aria-hidden="true"
  {style}
></span>

<style>
  /* The busy spinner (checking, downloading, verifying, progress toasts) turns, as on desktop. */
  .is-spinning { animation: miref-icon-spin 0.9s linear infinite; }
  @keyframes miref-icon-spin { to { transform: rotate(360deg); } }
  @media (prefers-reduced-motion: reduce) { .is-spinning { animation: none; } }
</style>
