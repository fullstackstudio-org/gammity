// Runs once before all workers: builds the binary (the UI is built by `npm run test:e2e`) and clears
// the run directories of an earlier run, stopping any server a killed run left behind.
import { existsSync, readdirSync, rmSync } from 'node:fs';
import { join } from 'node:path';
// @ts-ignore: plain JavaScript module without types.
import { buildBinary, killStale } from './server.mjs';
import { RUN_ROOT } from './worker';

export default function globalSetup() {
  buildBinary();
  if (!existsSync(RUN_ROOT)) return;
  for (const name of readdirSync(RUN_ROOT)) {
    if (!/^w\d+/.test(name)) continue;
    killStale(join(RUN_ROOT, name));
    rmSync(join(RUN_ROOT, name), { recursive: true, force: true });
  }
}
