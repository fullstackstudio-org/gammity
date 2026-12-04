// The `test` of the dashboard specs: Playwright's own, plus a gammity server per worker.
//
// - `gammity` (worker scope, automatic): starts `gammity run` on this worker's port and run
//   directory (see worker.ts and server.mjs) and stops it when the worker ends.
// - Every spec file starts on a fresh server: when a worker moves on to the next file, the server
//   is stopped, its run directory emptied and the initial config written again. So no spec sees
//   what another one changed, whatever the order or the worker. A `beforeAll` hook that talks to
//   the server calls `await gammity.forFile(testInfo.file)` first; tests get it automatically.
// - `baseURL` follows the worker's port.
//
// Specs import everything from here instead of '@playwright/test' (this module re-exports it).
import { test as base } from '@playwright/test';
// @ts-ignore: plain JavaScript module without types.
import { credentials, startServer } from './server.mjs';
import { BASE_URL, CONFIG, PORT, RUN_DIR, SLOT } from './worker';

export * from '@playwright/test';

export interface Gammity {
  port: number;
  url: string;
  runDir: string;
  config: string;
  /** Makes sure the server is fresh for this spec file: restarts it when another file used it. */
  forFile(file: string): Promise<void>;
  /** Restarts the server with the initial config, now. */
  restart(): Promise<void>;
}

export const test = base.extend<{ _freshPerFile: void }, { gammity: Gammity }>({
  gammity: [
    async ({}, use, workerInfo) => {
      if (workerInfo.parallelIndex !== SLOT) throw new Error(`TEST_PARALLEL_INDEX ${SLOT} != parallelIndex ${workerInfo.parallelIndex}`);
      const creds = credentials();
      let server = await startServer({ run: RUN_DIR, port: PORT, creds, label: 'initial' });
      let owner: string | undefined;
      const restart = async (label = '') => {
        await server.stop();
        server = await startServer({ run: RUN_DIR, port: PORT, creds, label });
      };
      await use({
        port: PORT,
        url: BASE_URL,
        runDir: RUN_DIR,
        config: CONFIG,
        restart,
        async forFile(file: string) {
          if (owner === file) return;
          if (owner !== undefined) await restart(file);
          owner = file;
        },
      });
      await server.stop();
    },
    { scope: 'worker', auto: true, timeout: 120_000 },
  ],
  _freshPerFile: [
    async ({ gammity }, use, testInfo) => {
      await gammity.forFile(testInfo.file);
      await use();
    },
    { auto: true, timeout: 90_000 },
  ],
  baseURL: async ({ gammity }, use) => {
    await use(gammity.url);
  },
});
