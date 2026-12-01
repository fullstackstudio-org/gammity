// Shaka Player in headless Chromium against a real `gammity run` with encrypting outputs
// (serve.mjs). Opt-in: see "Playing it in a browser" in docs/drm.md.
import { defineConfig } from '@playwright/test';

const port = Number(process.env.GAMMITY_DRM_PORT ?? 18090);

export default defineConfig({
  testDir: '.',
  testMatch: '*.spec.mjs',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 180_000,
  reporter: [['list']],
  outputDir: '.run/results',
  use: {
    baseURL: `http://127.0.0.1:${port + 1}`,
    trace: 'retain-on-failure',
    // Full Chromium in its new headless mode (the headless shell skips video decoding), with
    // background media suspension off so the muted video keeps decoding.
    channel: 'chromium',
    launchOptions: {
      args: [
        '--autoplay-policy=no-user-gesture-required',
        '--disable-background-media-suspend',
        '--disable-features=BackgroundVideoTrackOptimization',
        '--disable-renderer-backgrounding',
        // A software GPU, so decoded pictures reach the page (and can be read back).
        '--use-angle=swiftshader',
        '--enable-unsafe-swiftshader',
        '--ignore-gpu-blocklist',
      ],
    },
  },
  webServer: {
    command: 'node serve.mjs',
    url: `http://127.0.0.1:${port + 1}/ready`,
    reuseExistingServer: false,
    timeout: 600_000,
    stdout: 'pipe',
  },
});
