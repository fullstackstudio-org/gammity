// End-to-end tests of the dashboard against a real `gammity run`. Opt-in: `npm run test:e2e` builds
// the UI and needs a Playwright browser (docs/testing.md); the global setup builds the binary.
//
// Parallel runs: every worker starts its own gammity (e2e/test.ts, e2e/server.mjs) on its own port,
// GAMMITY_E2E_PORT (18080) + 20 x worker slot, with its own run directory ui/e2e/.run/w<slot>
// (config.json, data/, the fake DVB scenario, gammity.log). Each spec file starts on a fresh server
// with the initial config, so files do not depend on each other or on their order. The files run in
// parallel; the tests inside a file run in order on that file's server.
//
// GAMMITY_E2E_WORKERS sets the number of workers (default 4; 1 runs everything one after another).
import { join } from 'node:path';
import { defineConfig, devices } from '@playwright/test';
import { RUN_ROOT } from './e2e/worker';

const workers = Number(process.env.GAMMITY_E2E_WORKERS ?? 4);

// GAMMITY_E2E_BROWSER=firefox|webkit runs the tests in that engine (default: chromium; install it with
// `npx playwright install firefox webkit`). docs/compatibility.md records which specs pass in which engine.
const browsers = {
  chromium: {},
  firefox: devices['Desktop Firefox'],
  webkit: devices['Desktop Safari'],
} as const;
const browser = (process.env.GAMMITY_E2E_BROWSER ?? 'chromium') as keyof typeof browsers;
if (!(browser in browsers)) throw new Error(`GAMMITY_E2E_BROWSER must be one of ${Object.keys(browsers).join(', ')}`);

export default defineConfig({
  testDir: 'e2e',
  fullyParallel: false,
  workers,
  retries: 0,
  reporter: [['list']],
  // Under the run root, so GAMMITY_E2E_RUN_DIR moves the traces and screenshots too.
  outputDir: join(RUN_ROOT, 'results'),
  globalSetup: './e2e/global-setup.ts',
  globalTeardown: './e2e/global-teardown.ts',
  use: {
    // baseURL follows the worker's server (e2e/test.ts).
    // GAMMITY_E2E_CHANNEL=chrome runs the tests in an installed Google Chrome instead of the
    // Playwright download (no `playwright install` needed).
    channel: process.env.GAMMITY_E2E_CHANNEL || undefined,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [{ name: browser, use: browsers[browser] }],
});
