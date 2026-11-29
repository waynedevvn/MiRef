// e2e build of the viewer: the app's vite config with tests/e2e/entry.ts as the page script (a handle for the tests).
// Built by scripts/test_web_e2e.sh with the debug wasm (dev-links), because release wasm rejects localhost links.
import { defineConfig, mergeConfig, type Plugin } from 'vite';
import base from '../../vite.config';

const e2eEntry: Plugin = {
  name: 'miref-e2e-entry',
  transformIndexHtml: {
    order: 'pre',
    handler(html) {
      if (!html.includes('/src/main.ts')) throw new Error('index.html no longer loads /src/main.ts');
      return html.replace('/src/main.ts', '/tests/e2e/entry.ts');
    },
  },
};

export default mergeConfig(base, defineConfig({ root: new URL('../..', import.meta.url).pathname, plugins: [e2eEntry] }));
