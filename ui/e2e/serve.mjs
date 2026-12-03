// Starts a real `gammity run` for the end-to-end tests, on a temporary config with three users and
// two file streams. Playwright runs this as its web server; it stays in the foreground until it
// is stopped, then removes the temporary files.
//
// The directory of the temporary files is ui/e2e/.run by default (ignored by git): `config.json` is the file
// gammity reads and writes, so the tests can read it back to check what the dashboard saved.

import { spawn, spawnSync } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildDemo } from './dvb/make-ts.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
// GAMMITY_E2E_RUN_DIR lets parallel runs use separate data directories (specs read it via helpers.ts RUN_DIR).
const run = process.env.GAMMITY_E2E_RUN_DIR ? resolve(process.env.GAMMITY_E2E_RUN_DIR) : join(here, '.run');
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

// An API token for the "mirror" entry of ui.servers: this same server under another origin
// (localhost instead of 127.0.0.1), so the server switcher goes through CORS and Bearer auth.
const created = spawnSync(bin, ['token', 'create', '--name', 'mirror', '--role', 'operator'], { encoding: 'utf8' });
const createdText = `${created.stderr}\n${created.stdout}`;
const mirrorToken = createdText.match(/gmt_[0-9a-f]+/)?.[0];
const mirrorEntry = JSON.parse(createdText.slice(createdText.indexOf('{')));
if (!mirrorToken) {
  console.error('could not create the test API token');
  process.exit(1);
}

rmSync(run, { recursive: true, force: true });
mkdirSync(run, { recursive: true });
// DVB: the fake backend plays two synthetic transponders (see e2e/dvb/make-ts.mjs).
buildDemo(root, run);
const signal = { snr_db: 14.2, ber: 0.0000012, signal_pct: 72, unc_total: 0 };
const scenario = {
  devices: [
    {
      adapter: 0,
      name: 'Demo DVB-T2 tuner',
      systems: ['dvbt', 'dvbt2'],
      transponders: [
        { frequency_mhz: 498, file: 'demo-498.ts', lock_after_ms: 800, signal },
        { frequency_mhz: 506, file: 'demo-506.ts', lock_after_ms: 800, signal: { ...signal, snr_db: 11.6 } },
      ],
    },
    {
      adapter: 1,
      name: 'Demo DVB-S2 tuner',
      systems: ['dvbs', 'dvbs2'],
      transponders: [
        {
          frequency_mhz: 11778,
          polarization: 'v',
          file: 'demo-498.ts',
          lock_after_ms: 500,
          lock_lost: [{ at_ms: 6000, duration_ms: 600000 }],
          signal: { snr_db: 9.1, ber: 0.00002, signal_pct: 55, unc_total: 3 },
        },
      ],
    },
    { adapter: 2, name: 'Demo DVB-C tuner', systems: ['dvbc_annex_a'], accessible: false, access_error: 'permission denied on /dev/dvb/adapter2/frontend0 (add the service user to the video group)' },
    // A four-tuner DVB-C/T2 card: every adapter shares the sysfs path of the card. Nothing is on
    // the air for it (it never locks); the last tuner is held open by another program.
    ...[3, 4, 5, 6].map((adapter) => ({
      adapter,
      name: 'Demo quad DVB-C/T2 card',
      systems: ['dvbc_annex_a', 'dvbt', 'dvbt2'],
      device_path: '/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0',
      ...(adapter === 6 ? { held_by: 'tvheadend (4242)' } : {}),
    })),
  ],
};
writeFileSync(join(run, 'dvb-scenario.json'), `${JSON.stringify(scenario, null, 2)}\n`);

const config = {
  version: 1,
  http: { listeners: [{ bind: `127.0.0.1:${port}` }], cors_origins: [`http://127.0.0.1:${port}`] },
  // DVR: keep little free space on the (laptop) disk of the test run; one stream records.
  settings: { dvr: { min_free_gb: 1 } },
  api_tokens: [mirrorEntry],
  // The review dialog on every save is what most specs walk through; ux-pilot.spec.ts turns it off.
  ui: { review_changes: true, servers: [{ name: 'mirror', url: `http://localhost:${port}`, token: mirrorToken }] },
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
      dvr: { retention_h: 1, segment_s: 1 },
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'mpeg2_mp2_spts.ts') }],
      outputs: [{ type: 'http_ts', id: 'ts' }],
    },
    {
      // Idle until somebody asks: an on-demand stream with an on-demand preview (mosaic.spec.ts).
      id: 'lazy',
      name: 'Lazy channel',
      on_demand: { idle_timeout_s: 30 },
      inputs: [{ type: 'file', id: 'main', path: join(root, 'tests', 'fixtures', 'h264_aac_spts.ts'), loop: true }],
      outputs: [{ type: 'preview', id: 'pic', mode: 'on_demand' }],
    },
  ],
};
const file = join(run, 'config.json');
writeFileSync(file, `${JSON.stringify(config, null, 2)}\n`);

const env = { ...process.env, GAMMITY_DVB_BACKEND: `fake:${join(run, 'dvb-scenario.json')}` };
const child = spawn(bin, ['run', '-c', file], { cwd: root, stdio: 'inherit', env });
const stop = () => {
  child.kill('SIGTERM');
};
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
child.on('exit', (code) => {
  rmSync(join(run, 'config.json.bak'), { force: true });
  process.exit(code ?? 0);
});
