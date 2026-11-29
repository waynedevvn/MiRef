import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { lintSvelteSource, lintUiDir } from './lint-helper';

const here = path.dirname(fileURLToPath(import.meta.url));
const uiDir = path.resolve(here, '../../src/ui');

describe('ui svelte no-text-literal lint', () => {
  it('passes with zero user-visible text literals in web/src/ui', () => {
    const { files, violations } = lintUiDir(uiDir);
    expect(files.length).toBeGreaterThan(15);
    expect(violations).toEqual([]);
  });

  it('rejects hardcoded text nodes and user-visible attributes', () => {
    expect(lintSvelteSource('<button>Close</button>', 'bad.svelte').length).toBe(1);
    expect(lintSvelteSource('<p>Loading...</p>', 'bad.svelte').length).toBe(1);
    expect(lintSvelteSource('<input placeholder="Search" />', 'bad.svelte').length).toBe(1);
    expect(lintSvelteSource('<button title="Dismiss"></button>', 'bad.svelte').length).toBe(1);
    expect(lintSvelteSource('<button aria-label="Close"></button>', 'bad.svelte').length).toBe(1);
  });

  it('allows dynamic bindings from core props', () => {
    const ok = `
      <script lang="ts">let { label, tip }: { label: string; tip: string } = $props();</script>
      <button aria-label={tip}><span>{label}</span></button>
    `;
    expect(lintSvelteSource(ok, 'ok.svelte')).toEqual([]);
  });
});
