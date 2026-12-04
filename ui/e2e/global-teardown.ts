// Runs once after all workers: stops any server whose worker was killed before it could stop it.
import { existsSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
// @ts-ignore: plain JavaScript module without types.
import { killStale } from './server.mjs';
import { RUN_ROOT } from './worker';

export default function globalTeardown() {
  if (!existsSync(RUN_ROOT)) return;
  for (const name of readdirSync(RUN_ROOT)) if (/^w\d+/.test(name)) killStale(join(RUN_ROOT, name));
}
