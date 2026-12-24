import { readFileSync } from 'node:fs';
import { defineConfig, type Connect, type Plugin } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

function authCallback(): Plugin {
  const files = {
    '/auth/callback.html': ['callback.html', 'text/html'],
    '/auth/callback.js': ['callback.js', 'text/javascript'],
  } as const;
  const serve: Connect.NextHandleFunction = (req, res, next) => {
    const path = req.url?.split('?', 1)[0];
    if (path !== '/auth/callback.html' && path !== '/auth/callback.js') return next();
    const [name, type] = files[path];
    res.setHeader('Content-Type', `${type}; charset=utf-8`);
    res.setHeader('Referrer-Policy', 'no-referrer');
    res.setHeader('Content-Security-Policy', "default-src 'none'; script-src 'self'; base-uri 'none'");
    res.end(readFileSync(new URL(`../website/auth/${name}`, import.meta.url)));
  };
  return {
    name: 'miref-auth-callback',
    configureServer(server) { server.middlewares.use(serve); },
    configurePreviewServer(server) { server.middlewares.use(serve); },
  };
}

export default defineConfig({
  plugins: [svelte(), authCallback()],
  clearScreen: false,
  // Icons and fonts shared with the desktop shell, served at /icons/ and /fonts/ by dev and preview and copied into
  // every build (scripts/build_web.sh copies the same files), so a plain `vite build` shows them too.
  publicDir: '../spikes/gpui-native/assets',
  server: { port: 1430, strictPort: true, host: '127.0.0.1' },
  build: {
    target: 'es2022',
    chunkSizeWarningLimit: 1000,
    // `scripts/build_embed.sh`: the page another app puts in a frame (src/embed.ts) instead of the viewer.
    rollupOptions: process.env.MIREF_EMBED ? { input: 'embed.html' } : undefined,
  },
  worker: { format: 'es' },
});
