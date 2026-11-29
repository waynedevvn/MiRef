import { mount, unmount } from 'svelte';
import { focusUiNode, resetUnknownWarnings } from '../../../src/ui';
import type { UiNode } from '../../../src/ui/types';
import WidgetHost from './WidgetHost.svelte';

interface Call { kind: 'ui' | 'uiKey'; panel: string; id: string; value?: unknown; key?: string; mods?: number; text?: string }

let mounted: Record<string, unknown> | null = null;
let calls: Call[] = [];
let warnings: string[] = [];
let handledKeys = new Set<string>();

const origWarn = console.warn.bind(console);
console.warn = (...args: unknown[]) => {
  warnings.push(args.map(String).join(' '));
  origWarn(...args);
};

const api = {
  mount(panels: Record<string, UiNode>, opts: { touch?: boolean; handledKeys?: string[] } = {}) {
    if (mounted) unmount(mounted);
    resetUnknownWarnings();
    calls = [];
    warnings = [];
    handledKeys = new Set(opts.handledKeys ?? []);
    const root = document.getElementById('app')!;
    root.innerHTML = '';
    mounted = mount(WidgetHost, {
      target: root,
      props: {
        panels,
        touch: opts.touch ?? false,
        onUi: (panel, id, value) => calls.push({ kind: 'ui', panel, id, value }),
        onUiKey: (panel, id, key, _code, mods, text) => {
          calls.push({ kind: 'uiKey', panel, id, key, mods, text });
          return handledKeys.has(key);
        },
      },
    });
  },
  calls: () => calls.slice(),
  clear: () => { calls = []; },
  warnings: () => warnings.slice(),
  focusUi: (id: string | null) => focusUiNode(document, id),
  activeId: () => (document.activeElement as HTMLElement | null)?.closest('[data-node-id]')?.getAttribute('data-node-id') ?? null,
};

(window as unknown as { __widgets: typeof api }).__widgets = api;
