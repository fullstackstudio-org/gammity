// Starts and stops a real `gammity run` for the end-to-end tests: a temporary config with three
// users, three file streams and the fake DVB backend. Each Playwright worker runs its own server
// (see e2e/test.ts): its own port and its own run directory with the config, the data, the DVB
// scenario and the log. `node e2e/serve.mjs` starts one by hand.
//
// `config.json` in the run directory is the file gammity reads and writes, so the tests can read it
// back to check what the dashboard saved.

import { spawn, spawnSync } from 'node:child_process';
import { closeSync, existsSync, mkdirSync, openSync, readdirSync, readFileSync, rmSync, writeFileSync, writeSync } from 'node:fs';
import { connect } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { buildDemo } from './dvb/make-ts.mjs';

const here = dirname(fileURLToPath(import.meta.url));
export const root = resolve(here, '..', '..');
export const bin = join(root, 'target', 'debug', 'gammity');
export const PASSWORD = 'e2e-password-1';
/** The log of the server; it survives a restart in the same run directory. */
const LOG = 'gammity.log';
const PID = 'gammity.pid';

/** Builds the binary (a no-op when it is up to date). Throws when the build fails. */
export function buildBinary() {
  const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
  if (build.status !== 0) throw new Error(`cargo build -p gammity failed (${build.status})`);
}

/** The password hash of the test users and an API token for the "mirror" server entry. */
export function credentials() {
  const hashed = spawnSync(bin, ['hash-password'], { input: `${PASSWORD}\n`, encoding: 'utf8' });
  const hash = hashed.stdout.trim().split('\n').pop();
  if (!hash?.startsWith('$argon2')) throw new Error(`could not hash the test password: ${hashed.stderr}`);
  const created = spawnSync(bin, ['token', 'create', '--name', 'mirror', '--role', 'operator'], { encoding: 'utf8' });
  const text = `${created.stderr}\n${created.stdout}`;
  const mirrorToken = text.match(/gmt_[0-9a-f]+/)?.[0];
  if (!mirrorToken) throw new Error('could not create the test API token');
  const mirrorEntry = JSON.parse(text.slice(text.indexOf('{')));
  return { hash, mirrorToken, mirrorEntry };
}

/** Stops a server left behind by a worker that was killed (its pid file is still there). */
export function killStale(run) {
  const file = join(run, PID);
  if (!existsSync(file)) return;
  const pid = Number(readFileSync(file, 'utf8'));
  try {
    if (pid > 0) process.kill(pid, 'SIGKILL');
  } catch {
    // Already gone.
  }
  rmSync(file, { force: true });
}

function portInUse(port) {
  return new Promise((done) => {
    const socket = connect({ host: '127.0.0.1', port });
    socket.once('connect', () => {
      socket.destroy();
      done(true);
    });
    socket.once('error', () => done(false));
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Empties the run directory (the log stays) and writes the config and the DVB scenario. */
function prepare(run, port, creds) {
  mkdirSync(run, { recursive: true });
  for (const name of readdirSync(run)) if (name !== LOG) rmSync(join(run, name), { recursive: true, force: true });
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
    api_tokens: [creds.mirrorEntry],
    // The review dialog on every save is what most specs walk through; ux-pilot.spec.ts turns it off.
    // The "mirror" entry is this same server under another origin (localhost instead of 127.0.0.1),
    // so the server switcher goes through CORS and Bearer auth.
    ui: { review_changes: true, servers: [{ name: 'mirror', url: `http://localhost:${port}`, token: creds.mirrorToken }] },
    users: [
      { name: 'admin', password_hash: creds.hash, role: 'admin' },
      { name: 'operator', password_hash: creds.hash, role: 'operator' },
      { name: 'observer', password_hash: creds.hash, role: 'observer' },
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
  return file;
}

/**
 * Starts a server with the initial config in `run`, listening on `port`, and waits until it
 * answers. `log: 'inherit'` sends its output to this process; otherwise it goes to
 * `<run>/gammity.log`. Returns `stop()`, which waits until the process has exited.
 */
export async function startServer({ run, port, creds, log = 'file', label = '' }) {
  killStale(run);
  // A server of a previous worker in this slot may still be shutting down.
  for (let i = 0; (await portInUse(port)) && i < 100; i++) await sleep(100);
  if (await portInUse(port)) throw new Error(`port ${port} is still in use`);
  const file = prepare(run, port, creds);
  let out = 'inherit';
  if (log === 'file') {
    out = openSync(join(run, LOG), 'a');
    writeSync(out, `\n==== ${new Date().toISOString()} start on port ${port} ${label}\n`);
  }
  const env = { ...process.env, GAMMITY_DVB_BACKEND: `fake:${join(run, 'dvb-scenario.json')}` };
  const child = spawn(bin, ['run', '-c', file], { cwd: root, stdio: ['ignore', out, out], env });
  if (typeof out === 'number') closeSync(out);
  writeFileSync(join(run, PID), String(child.pid));
  const exited = new Promise((r) => child.once('exit', r));

  const stop = async () => {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGTERM');
      const timer = setTimeout(() => child.kill('SIGKILL'), 10_000);
      await exited;
      clearTimeout(timer);
    }
    rmSync(join(run, PID), { force: true });
    rmSync(join(run, 'config.json.bak'), { force: true });
  };

  const deadline = Date.now() + 60_000;
  for (;;) {
    if (child.exitCode !== null) throw new Error(`gammity exited with ${child.exitCode} on start (see ${join(run, LOG)})`);
    const up = await fetch(`http://127.0.0.1:${port}/api/v1/health`).then((r) => r.ok, () => false);
    if (up) break;
    if (Date.now() > deadline) {
      await stop();
      throw new Error(`gammity did not answer on port ${port} within 60 s (see ${join(run, LOG)})`);
    }
    await sleep(100);
  }
  // Settled: the file streams are on air and the on-demand one is idle (about 3 s after the start).
  // The specs were written against a server that had long been running, so they start from there.
  const headers = { Authorization: `Bearer ${creds.mirrorToken}` };
  for (;;) {
    const streams = await fetch(`http://127.0.0.1:${port}/api/v1/streams`, { headers })
      .then((r) => r.json())
      .then((j) => j.data ?? [], () => []);
    if (streams.length > 0 && streams.every((s) => s.status !== 'starting')) break;
    if (Date.now() > deadline) {
      await stop();
      throw new Error(`the streams on port ${port} did not settle within 60 s (see ${join(run, LOG)})`);
    }
    await sleep(100);
  }
  return { child, file, stop };
}
