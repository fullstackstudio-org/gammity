// Starts a real `gammity run` for the end-to-end tests, on a temporary config with three users and
// two file streams. Playwright runs this as its web server; it stays in the foreground until it
// is stopped, then removes the temporary files.
//
// The directory of the temporary files is ui/e2e/.run (ignored by git): `config.json` is the file
// gammity reads and writes, so the tests can read it back to check what the dashboard saved.

import { spawn, spawnSync } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const run = join(here, '.run');
const port = Number(process.env.GAMMITY_E2E_PORT ?? 18080);
export const PASSWORD = 'e2e-password-1';

const bin = join(root, 'target', 'debug', 'gammity');
const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
if (build.status !== 0) process.exit(build.status ?? 1);

const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
const hash = hashed.stdout.trim().split('\n').pop();
if (!hash?.startsWith('$argon2')) {
  console.error('could not hash the test password:', hashed.stderr);
  process.exit(1);
}

rmSync(run, { recursive: true, force: true });
mkdirSync(run, { recursive: true });
const config = {
  version: 1,
  http: { listeners: [{ bind: `127.0.0.1:${port}` }] },
  users: [
    { name: 'admin', password_hash: hash, role: 'admin' },
    { name: 'operator', password_hash: hash, role: 'operator' },
    { name: 'observer', password_hash: hash, role: 'observer' },
  ],
  streams: [
    {
      id: 'demo',
      name: 'Demo channel',
      tags: ['e2e'],
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts') }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    },
    {
      id: 'second',
      name: 'Second channel',
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'mpeg2_mp2_spts.ts') }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    },
  ],
};
const file = join(run, 'config.json');
writeFileSync(file, `${JSON.stringify(config, null, 2)}\n`);

const child = spawn(bin, ['run', '-c', file], { cwd: root, stdio: 'inherit' });
const stop = () => {
  child.kill('SIGTERM');
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
child.on('exit', (code) => {
  rmSync(join(run, 'config.json.bak'), { force: true });
  process.exit(code ?? 0);
});
