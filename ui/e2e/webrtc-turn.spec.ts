// WebRTC playback over a real TURN relay (docs/webrtc.md, "Testing with coturn"). Opt-in: it is skipped unless
// a TURN server is given through the environment (nothing of it is ever written to the repo):
//
//   GAMMITY_E2E_TURN_URL     turn:host:port[?transport=udp|tcp] or turns:... of a reachable TURN server
//   GAMMITY_E2E_TURN_USER    fixed TURN credentials ...
//   GAMMITY_E2E_TURN_PASS
//   GAMMITY_E2E_TURN_SECRET  ... or the shared secret of the TURN REST API (coturn static-auth-secret)
//   GAMMITY_E2E_TURN_HOST    optional: the address of this machine as the TURN server sees it (default: the
//                            first non-loopback IPv4 address). coturn refuses loopback peers, so gammity
//                            has to be reached on a real address.
//
// It starts a gammity of its own whose `webrtc.ice_servers` is that server, loads the embeddable player in
// Chromium with iceTransportPolicy "relay" forced (so no host, STUN or TCP path can carry the media), and
// checks that decoded video frames arrive and that the selected ICE candidate pair is a relay candidate.
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { mkdirSync, openSync, rmSync, writeFileSync } from 'node:fs';
import { networkInterfaces } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, test } from './test';
import { PORT, sideDir } from './worker';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '..', '..');
const run = sideDir('webrtc-turn');
const port = PORT + 14;
const udp = PORT + 15;
const bin = join(root, 'target', 'debug', 'gammity');
const fixture = join(root, 'tests', 'fixtures', 'h264cb_opus_spts.ts');

const turnUrl = process.env.GAMMITY_E2E_TURN_URL ?? '';
const turnUser = process.env.GAMMITY_E2E_TURN_USER ?? '';
const turnPass = process.env.GAMMITY_E2E_TURN_PASS ?? '';
const turnSecret = process.env.GAMMITY_E2E_TURN_SECRET ?? '';
const configured = turnUrl !== '' && ((turnUser !== '' && turnPass !== '') || turnSecret !== '');

/** The address the TURN server can reach this machine on. */
function peerHost(): string {
  if (process.env.GAMMITY_E2E_TURN_HOST) return process.env.GAMMITY_E2E_TURN_HOST;
  for (const list of Object.values(networkInterfaces())) {
    for (const a of list ?? []) if (a.family === 'IPv4' && !a.internal) return a.address;
  }
  return '127.0.0.1';
}

const host = peerHost();
const base = `http://${host}:${port}`;
let server: ChildProcess | undefined;

test.skip(!configured, 'set GAMMITY_E2E_TURN_URL and GAMMITY_E2E_TURN_USER + _PASS (or _SECRET) to run against a TURN server');

// Autoplay with sound is allowed; the relay-only policy is forced on every peer connection of the page.
test.use({ launchOptions: { args: ['--autoplay-policy=no-user-gesture-required'] } });

test.beforeAll(async () => {
  test.setTimeout(180_000);
  rmSync(run, { recursive: true, force: true });
  mkdirSync(run, { recursive: true });
  const turn = turnSecret !== '' ? { urls: [turnUrl], secret: turnSecret } : { urls: [turnUrl], username: turnUser, password: turnPass };
  const config = {
    version: 1,
    http: { listeners: [{ bind: `${host}:${port}` }] },
    webrtc: { listen: `${host}:${udp}`, ice_servers: [turn] },
    streams: [
      {
        id: 'live',
        name: 'Live',
        inputs: [{ type: 'file', id: 'main', path: fixture, loop: true }],
        outputs: [{ type: 'webrtc', id: 'rt' }],
      },
    ],
  };
  // The credentials stay in this run directory (git-ignored), never in the repo.
  writeFileSync(join(run, 'config.json'), `${JSON.stringify(config, null, 2)}\n`);
  const check = spawnSync(bin, ['check', join(run, 'config.json')], { cwd: root, stdio: 'inherit' });
  if (check.status !== 0) {
    const build = spawnSync('cargo', ['build', '-p', 'gammity'], { cwd: root, stdio: 'inherit' });
    expect(build.status).toBe(0);
  }
  const log = openSync(join(run, 'gammity.log'), 'w');
  server = spawn(bin, ['run', '-c', join(run, 'config.json')], { cwd: root, stdio: ['ignore', log, log] });
  for (let i = 0; i < 100; i++) {
    const answer = await fetch(`${base}/webrtc/live/whep`, { method: 'OPTIONS' }).catch(() => null);
    if (answer?.ok) break;
    await new Promise((r) => setTimeout(r, 500));
  }
});

test.afterAll(() => {
  server?.kill('SIGTERM');
});

test('the player plays over a TURN relay with relay-only ICE', async ({ page }) => {
  // The server hands the TURN server to the viewer, with per-viewer credentials, before any offer.
  const preflight = await fetch(`${base}/webrtc/live/whep`, { method: 'OPTIONS' });
  expect(preflight.headers.get('link') ?? '').toContain('rel="ice-server"');
  // Force relay-only ICE and keep the peer connections for getStats().
  await page.addInitScript(() => {
    const Native = window.RTCPeerConnection;
    const pcs: RTCPeerConnection[] = [];
    (window as unknown as { __pcs: RTCPeerConnection[] }).__pcs = pcs;
    window.RTCPeerConnection = class extends Native {
      constructor(config?: RTCConfiguration) {
        super({ ...config, iceTransportPolicy: 'relay' });
        pcs.push(this);
      }
    };
  });
  await page.goto(`${base}/embed/live?autoplay=1&mode=realtime`);
  await page.waitForFunction(() => (document.querySelector('video')?.getVideoPlaybackQuality().totalVideoFrames ?? 0) > 25, null, {
    timeout: 30_000,
  });
  await page.waitForTimeout(3000);
  const stats = await page.evaluate(async () => {
    const pc = (window as unknown as { __pcs: RTCPeerConnection[] }).__pcs[0];
    const report = await pc.getStats();
    const all = new Map<string, Record<string, unknown>>();
    report.forEach((s) => all.set(s.id, s));
    let pairId: unknown;
    all.forEach((s) => {
      if (s.type === 'transport' && s.selectedCandidatePairId) pairId = s.selectedCandidatePairId;
    });
    const pair = all.get(pairId as string) as { localCandidateId: string; remoteCandidateId: string; state: string } | undefined;
    const types = { local: [] as string[], remote: [] as string[] };
    all.forEach((s) => {
      if (s.type === 'local-candidate') types.local.push(String(s.candidateType));
      if (s.type === 'remote-candidate') types.remote.push(String(s.candidateType));
    });
    const video = [...all.values()].find((s) => s.type === 'inbound-rtp' && s.kind === 'video') as
      | { framesDecoded: number; bytesReceived: number }
      | undefined;
    return {
      policy: pc.getConfiguration().iceTransportPolicy,
      pair: pair && {
        state: pair.state,
        local: all.get(pair.localCandidateId)?.candidateType,
        remote: all.get(pair.remoteCandidateId)?.candidateType,
        relayProtocol: all.get(pair.localCandidateId)?.relayProtocol,
      },
      types,
      framesDecoded: video?.framesDecoded ?? 0,
      bytes: video?.bytesReceived ?? 0,
    };
  });
  expect(stats.policy).toBe('relay');
  // Relay-only: every local candidate the browser gathered is a relay candidate.
  expect(stats.types.local.length).toBeGreaterThan(0);
  expect(new Set(stats.types.local)).toEqual(new Set(['relay']));
  // The selected pair carries the media through the relay, to gammity's host candidate.
  expect(stats.pair?.state).toBe('succeeded');
  expect(stats.pair?.local).toBe('relay');
  expect(stats.pair?.remote).toBe('host');
  expect(stats.framesDecoded).toBeGreaterThan(25);
  expect(stats.bytes).toBeGreaterThan(10_000);
  console.log(`selected pair: local=${stats.pair?.local} (${stats.pair?.relayProtocol ?? '?'}) remote=${stats.pair?.remote}`);
});
