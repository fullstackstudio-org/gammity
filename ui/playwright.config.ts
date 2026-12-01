// End-to-end tests of the dashboard against a real `gammity run` (see e2e/serve.mjs). Opt-in:
// `npm run test:e2e` builds the UI and the binary and needs a Playwright browser (docs/testing.md).
import { defineConfig } from '@playwright/test';

const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

export default defineConfig({
  testDir: 'e2e',
  // One server and one config file: the tests run one after the other, in file order.
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [['list']],
  outputDir: 'e2e/.run/results',
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    // GAMMITY_E2E_CHANNEL=chrome runs the tests in an installed Google Chrome instead of the
    // Playwright download (no `playwright install` needed).
    channel: process.env.GAMMITY_E2E_CHANNEL || undefined,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  webServer: {
    command: 'node e2e/serve.mjs',
    url: `http://127.0.0.1:${port}/api/v1/health`,
    reuseExistingServer: false,
    timeout: 240_000,
    stdout: 'pipe',
  },
});
