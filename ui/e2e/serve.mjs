// Starts the end-to-end test server by hand: the same `gammity run` that each Playwright worker gets
// (see server.mjs and test.ts), on GAMMITY_E2E_PORT (18080) in ui/e2e/.run/manual
// (GAMMITY_E2E_RUN_DIR moves the parent directory). It stays in the foreground until it is stopped.
// The test run itself does not use this script.

import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildBinary, credentials, killStale, startServer } from './server.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const runRoot = process.env.GAMMITY_E2E_RUN_DIR ? resolve(process.env.GAMMITY_E2E_RUN_DIR) : join(here, '.run');
const run = join(runRoot, 'manual');
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);

let server;
const stop = async () => {
  // Stopped while it was still starting: the pid file names the process.
  if (server) await server.stop();
  else killStale(run);
  process.exit(0);
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);

buildBinary();
server = await startServer({ run, port, creds: credentials(), log: 'inherit' });
console.log(`gammity is up on http://127.0.0.1:${port} (run directory ${run}); Ctrl-C stops it`);
server.child.on('exit', (code) => process.exit(code ?? 0));
