import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// The Rust binary embeds `dist/` and serves `index.html` for unknown non-API routes.
// Asset paths are relative so one build works at the root and under any URL base
// (`LIBRISYNC_URL_BASE`): the server rewrites index.html's `./` references to absolute
// ones under the base as it serves the page (server/src/web.rs), which keeps deep links
// working. Code-split chunks resolve against their importer, so they need nothing.
const backend = process.env.LIBRISYNC_DEV_BACKEND ?? 'http://localhost:8383';
// The dev server itself runs at the root; a backend started with LIBRISYNC_URL_BASE gets
// the base added to proxied requests.
const backendBase = (process.env.LIBRISYNC_URL_BASE ?? '').trim().replace(/^\/*/, '/').replace(/\/+$/, '');
const toBackend = (path: string) => `${backendBase}${path}`;

export default defineConfig({
  base: './',
  plugins: [react()],
  server: {
    proxy: {
      // SSE (`/api/v1/events`) goes through the same proxy; http-proxy streams it
      // as long as nothing buffers the response.
      '/api': { target: backend, changeOrigin: false, rewrite: toBackend },
      '/ping': { target: backend, changeOrigin: false, rewrite: toBackend },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
  },
});
