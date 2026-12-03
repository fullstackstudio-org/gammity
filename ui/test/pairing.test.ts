// The pure helpers of pairing and the cluster key. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { generatedLabel, generatedOf } from '../src/lib/generated.ts';
import { createHash } from 'node:crypto';
import { addressOptions, isLoopbackUrl, addressProblem, advertisedAddress, codeSummary, countdown, readCode, hasListenerFor, listenerPort, listenersOf, prefillUrl, keyLine, keyRotating, shownState, type KeyView } from '../src/lib/pairing.ts';

test('countdown: seconds, minutes, hours, expired', () => {
  const now = 1_000_000;
  assert.equal(countdown(now + 12_000, now), '12 s');
  assert.equal(countdown(now + 60_000, now), '1 min');
  assert.equal(countdown(now + 65_000, now), '1 min 5 s');
  assert.equal(countdown(now + 899_000, now), '14 min 59 s');
  assert.equal(countdown(now + 3_600_000, now), '1 h');
  assert.equal(countdown(now + 3_720_000, now), '1 h 2 min');
  assert.equal(countdown(now, now), 'Expired');
  assert.equal(countdown(now - 5, now), 'Expired');
  assert.equal(countdown(now + 400, now), 'Expired');
});

test('a pending code past its time shows as expired', () => {
  assert.equal(shownState({ state: 'pending', expires_ms: 100 }, 200), 'expired');
  assert.equal(shownState({ state: 'pending', expires_ms: 300 }, 200), 'pending');
  assert.equal(shownState({ state: 'used', expires_ms: 100 }, 200), 'used');
  assert.equal(shownState({ state: 'revoked', expires_ms: 100 }, 200), 'revoked');
});

test('listener ports by role', () => {
  const l = [{ bind: '0.0.0.0:8000', roles: ['api', 'ui'] }, { bind: '[::]:8443', roles: ['cluster', 'link'] }, { bind: '0.0.0.0:9000' }];
  assert.equal(listenerPort(l, 'api'), 8000);
  assert.equal(listenerPort(l, 'cluster'), 8443);
  assert.equal(listenerPort(l, 'play'), 9000);
  assert.equal(listenerPort([{ bind: '0.0.0.0:8000', roles: ['api'] }], 'link'), null);
  assert.equal(listenerPort(undefined, 'link'), null);
  assert.equal(hasListenerFor(l, 'cluster'), true);
  assert.equal(hasListenerFor(l, 'play'), true);
  assert.equal(hasListenerFor(l.slice(0, 2), 'play'), false);
  assert.deepEqual(listenersOf({ http: { listeners: l } }), l);
  assert.deepEqual(listenersOf(null), []);
});

test('the prefilled address takes the host of the dashboard and the port of the listener', () => {
  const l = [{ bind: '0.0.0.0:8443', roles: ['cluster'] }];
  assert.equal(prefillUrl({ protocol: 'https:', hostname: 'n1.example.com' }, l, 'cluster'), 'https://n1.example.com:8443');
  assert.equal(prefillUrl({ protocol: 'http:', hostname: '10.0.0.5' }, l, 'cluster'), 'http://10.0.0.5:8443');
  assert.equal(prefillUrl({ protocol: 'http:', hostname: '::1' }, l, 'cluster'), 'http://[::1]:8443');
  assert.equal(prefillUrl({ protocol: 'http:', hostname: 'x' }, l, 'link'), '');
});

const keyView = (extra: Partial<KeyView> = {}): KeyView => ({
  automatic: true,
  paused: null,
  env: false,
  epoch: 0,
  last_rotation_ms: null,
  next_rotation_ms: null,
  previous_until_ms: null,
  rotating: false,
  rotation: null,
  rotator: 'n1',
  is_rotator: false,
  interval_days: 30,
  grace_days: 7,
  needs_rejoin: [],
  locked_out: false,
  can_rotate: true,
  ...extra,
});

test('the cluster key line says when the key changed and changes next', () => {
  const date = (ms: number) => `D${ms}`;
  assert.equal(keyLine(keyView(), date), 'Cluster key: rotated automatically · not rotated yet');
  assert.equal(
    keyLine(keyView({ epoch: 5, last_rotation_ms: 5, next_rotation_ms: 9 }), date),
    'Cluster key: rotated automatically · last rotation D5 · next D9',
  );
  assert.equal(keyLine(keyView({ rotating: true, last_rotation_ms: 5, next_rotation_ms: 9 }), date), 'Cluster key: rotated automatically · rotating now');
  assert.equal(keyLine(keyView({ env: true, automatic: false }), date), 'Cluster key: managed in an environment variable (not rotated by gammity)');
  assert.equal(keyLine(keyView({ automatic: false }), date), 'Cluster key: not rotated automatically');
});

test('the cluster key block polls only while a rotation runs', () => {
  const run = (phase: 'offer' | 'switch' | 'done' | 'abandoned') => ({ phase, reason: 'manual' as const, revoke: false, started_ms: 1, waiting: {}, catching_up: [] });
  assert.equal(keyRotating(null), false);
  assert.equal(keyRotating(keyView()), false);
  assert.equal(keyRotating(keyView({ rotating: true })), true);
  assert.equal(keyRotating(keyView({ rotation: run('offer') })), true);
  assert.equal(keyRotating(keyView({ rotation: run('switch') })), true);
  assert.equal(keyRotating(keyView({ rotation: run('done') })), false);
});

test('an address is a base url without a path', () => {
  assert.equal(addressProblem('https://n1.example.com:8443'), null);
  assert.equal(addressProblem(' http://10.0.0.5:8443/ '), null);
  assert.ok(addressProblem(''));
  assert.ok(addressProblem('n1.example.com'));
  assert.ok(addressProblem('ftp://n1.example.com'));
  assert.ok(addressProblem('https://user:pw@n1.example.com'));
  assert.ok(addressProblem('https://n1.example.com/link'));
});

test('generated secrets are read from a write answer and named for people', () => {
  assert.deepEqual(generatedOf({ revision: 'r', generated: [{ path: 'link.peers[1].key', secret: 'x' }, { path: 1 }] }), [
    { path: 'link.peers[1].key', secret: 'x' },
  ]);
  assert.deepEqual(generatedOf({ revision: 'r' }), []);
  assert.deepEqual(generatedOf(null), []);
  assert.equal(generatedLabel('link.peers[1].key'), 'Key of link peer 2');
  assert.equal(generatedLabel('cluster.secret'), 'Cluster secret');
});

/** A join code as the server makes it (docs: crates/gammity-api/src/pairing/code.rs). */
function makeCode(kind: 1 | 2, target: string, url: string, opts: { pinned?: boolean; expiresS?: number; version?: number } = {}): string {
  const enc = new TextEncoder();
  const exp = Buffer.alloc(8);
  exp.writeBigUInt64BE(BigInt(opts.expiresS ?? 2_000_000_000));
  const parts = [Buffer.from([opts.version ?? 1, kind, opts.pinned ? 1 : 0]), Buffer.alloc(8, 1), Buffer.alloc(20, 2), exp];
  if (opts.pinned) parts.push(Buffer.alloc(32, 3));
  for (const t of [target, url]) parts.push(Buffer.from([enc.encode(t).length]), Buffer.from(enc.encode(t)));
  const body = Buffer.concat(parts);
  const sum = createHash('sha256').update(body).digest().subarray(0, 4);
  return `gmj1-${Buffer.concat([body, sum]).toString('base64url')}`;
}

test('a join code says whether it joins a cluster or links a server', () => {
  const cluster = readCode(makeCode(1, 'node-3', 'https://a.example.com:8443', { pinned: true }));
  assert.ok(cluster.ok);
  assert.deepEqual(cluster.info, { kind: 'cluster', target: 'node-3', url: 'https://a.example.com:8443', expiresMs: 2_000_000_000_000, pinned: true });
  assert.match(codeSummary(cluster.info), /joins the cluster at https:\/\/a\.example\.com:8443 as the node "node-3"/);
  const link = readCode(`  ${makeCode(2, 'edge-2', 'http://10.0.0.1:8443')}\n`);
  assert.ok(link.ok);
  assert.equal(link.info.kind, 'link');
  assert.equal(link.info.pinned, false);
  assert.match(codeSummary(link.info), /read streams from http:\/\/10\.0\.0\.1:8443 .*"edge-2"/);
});

test('a text that is not a join code gets a clear problem', () => {
  const problem = (t: string) => {
    const r = readCode(t);
    assert.equal(r.ok, false);
    return r.ok ? '' : r.problem;
  };
  assert.match(problem(''), /Paste the join code/);
  assert.match(problem('hello'), /starts with gmj1-/);
  assert.match(problem('gmj1-!!!'), /damaged/);
  assert.match(problem('gmj1-AAAA'), /damaged/);
  assert.match(problem(makeCode(1, 'n', 'http://x', { version: 2 })), /newer version/);
  const cut = makeCode(1, 'node-3', 'https://a.example.com:8443').slice(0, 60);
  assert.match(problem(cut), /damaged/);
});

test('the advertised address comes from the config', () => {
  const config = {
    link: { advertise: 'https://origin.example:8443/' },
    cluster: { id: 'b', nodes: [{ id: 'a', url: 'https://a:1' }, { id: 'b', url: 'https://10.0.0.2:8443' }] },
  };
  assert.equal(advertisedAddress(config, 'link'), 'https://origin.example:8443');
  assert.equal(advertisedAddress(config, 'cluster'), 'https://10.0.0.2:8443');
  assert.equal(advertisedAddress({}, 'link'), null);
  assert.equal(advertisedAddress(null, 'cluster'), null);
  assert.equal(advertisedAddress({ link: { advertise: 'not an address' } }, 'link'), null);
});

test('loopback addresses are recognised', () => {
  assert.equal(isLoopbackUrl('http://127.0.0.1:8443'), true);
  assert.equal(isLoopbackUrl('https://localhost:8443'), true);
  assert.equal(isLoopbackUrl('http://[::1]:8443'), true);
  assert.equal(isLoopbackUrl('https://10.20.0.5:8443'), false);
  assert.equal(isLoopbackUrl('https://node.example.com'), false);
  assert.equal(isLoopbackUrl('not a url'), false);
});

test('the advertised address is the first option, once', () => {
  const where = { protocol: 'http:', hostname: '127.0.0.1', port: '8000' };
  const l = [{ bind: '0.0.0.0:8443', roles: ['link'] }];
  const ifaces = [{ name: 'eth0', ipv4: ['10.20.0.5'] }];
  const o = addressOptions(where, l, 'link', ifaces, 'http://10.20.0.5:8443');
  assert.equal(o[0].url, 'http://10.20.0.5:8443');
  assert.match(o[0].label, /advertised/);
  assert.equal(o.filter((x) => x.url === 'http://10.20.0.5:8443').length, 1);
  assert.equal(addressOptions(where, l, 'link', ifaces)[0].url, 'http://127.0.0.1:8443');
});
