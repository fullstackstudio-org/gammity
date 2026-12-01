// The helpers of the cluster pages: load bars, group hints for the placement form, the standby
// switch rules, replication lag and the sync words.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { gpuLines, groupHint, lagTone, lagWord, loadBars, nodeUiBase, skewWord, streamHrefOn, switchPlan, syncWord, toneOf, witnessText } from '../src/lib/cluster.ts';

const status = (extra: object = {}) => ({
  load: { cpu_percent: 42, mbps_out: 800, sessions: 90 },
  capacity: { mbps_out: 1000, sessions: 100, cpu: 8, gpus: [{ id: 'nvidia:0', name: 'RTX', sessions: 3, max_sessions: 8, memory_used_mb: 2048, memory_max_mb: 8192 }] },
  usage: { cpu: 2, mbps_out: 200 },
  ...extra,
});

test('load bars: CPU from the percentage, bandwidth and sessions against the declared capacity', () => {
  const [cpu, bw, sess] = loadBars({ status: status() } as never);
  assert.equal(cpu.fraction, 0.42);
  assert.equal(cpu.text, '42 %');
  assert.equal(cpu.tone, 'ok');
  assert.equal(bw.fraction, 0.8);
  assert.equal(bw.tone, 'warn');
  assert.equal(bw.text, '800 Mbit/s of 1.0 Gbit/s');
  assert.equal(sess.fraction, 0.9);
  assert.equal(sess.tone, 'bad');
  assert.deepEqual(loadBars({ status: null } as never), []);
  // No capacity: the number is printed without a bar.
  const [, bw2] = loadBars({ status: { load: { mbps_out: 20 }, capacity: {} } } as never);
  assert.equal(bw2.fraction, null);
  assert.equal(bw2.text, '20 Mbit/s');
  assert.equal(toneOf(0.85), 'bad');
  assert.equal(toneOf(0.7), 'warn');
});

test('GPUs: sessions and memory in use, degraded marked', () => {
  const [g] = gpuLines(status().capacity.gpus as never);
  assert.equal(g.sessions, '3 of 8');
  assert.equal(g.memory, '2 of 8 GiB');
  assert.equal(g.degraded, false);
  assert.equal(gpuLines([{ id: 'x', degraded: true }] as never)[0].degraded, true);
  assert.deepEqual(gpuLines(undefined), []);
});

test('clock skew and config sync in words', () => {
  assert.equal(skewWord(120), '120 ms');
  assert.equal(skewWord(-31_000), '-31.0 s');
  assert.equal(skewWord(null), '-');
  assert.deepEqual(syncWord(undefined), { text: 'Not shared', bad: false });
  assert.deepEqual(syncWord({ enabled: true, out_of_sync: true }), { text: 'Out of sync', bad: true });
  assert.deepEqual(syncWord({ enabled: true, applied: { term: 1, seq: 2 }, committed: { term: 1, seq: 2 } }), { text: 'In sync', bad: false });
  assert.deepEqual(syncWord({ enabled: true, applied: { term: 1, seq: 1 }, committed: { term: 1, seq: 2 } }), { text: 'Catching up', bad: false });
});

test('capacity hint of a group: nodes up, free cores and bandwidth, GPUs', () => {
  const nodes = [
    { id: 'a', state: 'up', status: status() },
    { id: 'b', state: 'down', status: status() },
    { id: 'c', state: 'up', status: status({ usage: { cpu: 8, mbps_out: 1000 } }) },
  ] as never;
  const hint = groupHint({ id: 'g', nodes: ['a', 'b', 'c'] }, nodes);
  assert.equal(hint.nodes, 3);
  assert.equal(hint.up, 2);
  assert.equal(hint.text, '2 of 3 nodes up, 6 cores free, 800 Mbit/s out free, 2 GPUs');
  assert.equal(groupHint(undefined, nodes).text, 'unknown group');
});

test('standby switch: a graceful hand-over, or force only when the peer is down', () => {
  const sb = (role: string, up: boolean) => ({ node: 'n1', role, peer: { id: 'n2', up }, witnesses: [] }) as never;
  assert.deepEqual(switchPlan(sb('active', true)), { to: 'n2', graceful: true, forceOffered: false, refused: null });
  const lonely = switchPlan(sb('active', false));
  assert.equal(lonely.forceOffered, false);
  assert.ok(lonely.refused);
  assert.deepEqual(switchPlan(sb('passive', true)), { to: 'n1', graceful: true, forceOffered: false, refused: null });
  const dead = switchPlan(sb('passive', false));
  assert.equal(dead.forceOffered, true);
  assert.match(dead.refused ?? '', /by force/);
  assert.equal(witnessText({ witnesses: [] } as never), 'none configured');
  assert.equal(witnessText({ witnesses: [{ reachable: true }, { reachable: false }, { reachable: true }] } as never), '2 of 3 reachable');
});

test('replication lag in words and tone', () => {
  assert.equal(lagWord(0.2), 'in step');
  assert.equal(lagWord(45), '45 s');
  assert.equal(lagWord(754), '13 min');
  assert.equal(lagWord(7200), '2.0 h');
  assert.equal(lagTone(10), 'ok');
  assert.equal(lagTone(60), 'warn');
  assert.equal(lagTone(900), 'bad');
});

test('click-through addresses: this dashboard, another node, or none known', () => {
  const cfg = [{ id: 'n2', api_url: 'https://n2.example:8000/' }, { id: 'n3' }];
  assert.equal(nodeUiBase('n1', 'n1', cfg), '');
  assert.equal(nodeUiBase('n2', 'n1', cfg), 'https://n2.example:8000');
  assert.equal(nodeUiBase('n3', 'n1', cfg), null);
  assert.equal(streamHrefOn('', 'a b'), '#/streams/a%20b');
  assert.equal(streamHrefOn('https://n2.example:8000', 'x'), 'https://n2.example:8000/#/streams/x');
  assert.equal(streamHrefOn(null, 'x'), null);
});
