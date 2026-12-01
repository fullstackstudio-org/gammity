import { resolve } from 'node:path';
import { defineConfig } from 'vite';

// The embeddable player (ui/embed/): a second, small build next to the dashboard. It writes
// ui/dist/embed/ (run it after the dashboard build, which empties ui/dist first); gammity serves
// the files at /embed-assets/ and fills in the page template (embed/index.html) per stream. No
// framework and no CSS tool: the page is a <video> and a control bar. hls.js is a lazy chunk.
export default defineConfig({
  root: resolve(import.meta.dirname, 'embed'),
  base: '/embed-assets/',
  publicDir: false,
  build: {
    outDir: resolve(import.meta.dirname, 'dist/embed'),
    emptyOutDir: true,
    target: 'es2022',
    // hls.js is the lazy chunk and is meant to be big; the entry is a few KiB.
    chunkSizeWarningLimit: 600,
    // Hashed names everywhere: the server caches every file but the page for good.
    assetsDir: '',
    rollupOptions: {
      output: {
        entryFileNames: 'embed-[hash].js',
        chunkFileNames: '[name]-[hash].js',
        assetFileNames: 'embed-[hash][extname]',
      },
    },
  },
});
