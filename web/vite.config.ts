import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
export default defineConfig({
  plugins: [svelte()],
  clearScreen: false,
  // Icons and fonts shared with the desktop shell, served at /icons/ and /fonts/ by dev and preview and copied into
  // every build (scripts/build_web.sh copies the same files), so a plain `vite build` shows them too.
  publicDir: '../spikes/gpui-native/assets',
  server: { port: 1430, strictPort: true, host: '127.0.0.1' },
  build: { target: 'es2022', chunkSizeWarningLimit: 1000 },
  worker: { format: 'es' },
});
