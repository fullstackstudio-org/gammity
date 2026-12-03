import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';

// The gammity server (cargo run -p gammity -- run -c examples/minimal.json) listens on 8000.
// Set GAMMITY_BACKEND to proxy to another server, for example GAMMITY_BACKEND=http://10.0.0.5:8000.
const backend = process.env.GAMMITY_BACKEND ?? 'http://127.0.0.1:8000';

export default defineConfig({
  plugins: [tailwindcss(), svelte()],
  server: {
    // Test runs write results, traces and builds; watching them reloads the dev page for nothing.
    watch: { ignored: ['**/e2e*/**', '**/dist/**', '**/test-results/**', '**/playwright*.config.ts'] },
    proxy: {
      '/api': { target: backend, changeOrigin: true, ws: true },
      // Play paths of streams (`/{stream}/index.m3u8`, `/{stream}/mpegts`, segments, previews):
      // every path of two or more segments that is not one of Vite's own.
      '^/(?!@|src/|node_modules/|api/)[^/]+/.+': { target: backend, changeOrigin: true },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
  },
});
