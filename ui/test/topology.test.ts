// The layout of the cluster topology view: columns in stage order, deterministic positions whatever
// the order of the input, bundling of flows and aggregation per group pair at 64 nodes and 500 flows.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  buildHops,
  filterHops,
  hopsOfEdge,
  layout,
  orderGroups,
  shouldAggregate,
  strokeWidth,
  touched,
  worse,
  type Hop,
  type PlacedStream,
  type PlacedTranscoder,
  type TopoGroup,
  type TopoJob,
  type TopoNodeState,
} from '../src/lib/topology.ts';

const groups: TopoGroup[] = [
  { id: 'edge', roles: ['deliver', 'balancer'], nodes: ['e2', 'e1', 'e10'] },
  { id: 'rec', roles: ['dvr'], nodes: ['r1'] },
  { id: 'in', roles: ['ingest'], nodes: ['i1', 'i2'] },
  { id: 'tc', roles: ['transcode'], nodes: ['t1'] },
];

test('groups are columns in stage order, then by id', () => {
  assert.deepEqual(orderGroups(groups).map((g) => g.id), ['in', 'tc', 'rec', 'edge']);
  // A group without a known role goes last; two groups of the same stage sort by id.
  const more = [...groups, { id: 'zz', roles: [], nodes: [] }, { id: 'in2', roles: ['ingest'], nodes: [] }];
  assert.deepEqual(orderGroups(more).map((g) => g.id), ['in', 'in2', 'tc', 'rec', 'edge', 'zz']);
});

const streams: PlacedStream[] = [
  { id: 's1', placement: { ingest: 'in', deliver: ['edge'], dvr: { group: 'rec' } } },
  { id: 's2', placement: { ingest: 'in', deliver: ['edge'] } },
];
const transcoders: PlacedTranscoder[] = [{ id: 'ladder', source: 's1', placement: { group: 'tc' } }];
const jobs: TopoJob[] = [
  { id: 'ingest:s1', kind: 'ingest', subject: 's1', group: 'in', node: 'i1', state: 'assigned', reported: 'running' },
  { id: 'ingest:s2', kind: 'ingest', subject: 's2', group: 'in', node: 'i2', state: 'assigned', reported: 'running' },
  { id: 'transcode:ladder', kind: 'transcode', subject: 'ladder', group: 'tc', node: 't1', state: 'assigned', reported: 'running' },
  { id: 'dvr:s1#0', kind: 'dvr', subject: 's1', group: 'rec', node: 'r1', state: 'assigned', reported: 'starting' },
];
const nodes: TopoNodeState[] = [
  { id: 'i1', state: 'up', bps: { 'ingest:s1': 8_000_000 } },
  { id: 'i2', state: 'up', bps: { 'ingest:s2': 4_000_000 } },
  { id: 't1', state: 'up', bps: {} },
  { id: 'r1', state: 'up', bps: {} },
];

test('hops: ingest to transcode, record and deliver, with the bitrate of the ingest job and a state', () => {
  const hops = buildHops(streams, transcoders, jobs, nodes);
  assert.deepEqual(
    hops.map((h) => `${h.stream}:${h.stage}:${h.from.node}>${h.to.group}/${h.to.node}`),
    ['s1:transcode:i1>tc/t1', 's1:dvr:i1>rec/r1', 's1:deliver:i1>edge/null', 's2:deliver:i2>edge/null'],
  );
  assert.equal(hops[0].bps, 8_000_000);
  assert.equal(hops[0].state, 'ok');
  // The recording job has not reported yet: waiting.
  assert.equal(hops[1].state, 'wait');
});

test('a down node makes its hops bad, a pending job waits, a move is a warning', () => {
  const down = nodes.map((n) => (n.id === 't1' ? { ...n, state: 'down' } : n));
  assert.equal(buildHops(streams, transcoders, jobs, down)[0].state, 'bad');
  const pending = jobs.map((j) => (j.id === 'transcode:ladder' ? { ...j, node: null, state: 'pending' } : j));
  const h = buildHops(streams, transcoders, pending, nodes)[0];
  assert.equal(h.state, 'wait');
  assert.equal(h.to.node, null);
  const moving = jobs.map((j) => (j.id === 'transcode:ladder' ? { ...j, state: 'moving' } : j));
  assert.equal(buildHops(streams, transcoders, moving, nodes)[0].state, 'warn');
  assert.equal(worse('ok', 'bad'), 'bad');
  assert.equal(worse('wait', 'warn'), 'warn');
});

test('the filter keeps hops of one stream, group or node', () => {
  const hops = buildHops(streams, transcoders, jobs, nodes);
  assert.equal(filterHops(hops, {}).length, 4);
  assert.deepEqual(filterHops(hops, { stream: 's2' }).map((h) => h.stream), ['s2']);
  assert.equal(filterHops(hops, { group: 'rec' }).length, 1);
  assert.equal(filterHops(hops, { node: 'i1' }).length, 3);
  assert.equal(filterHops(hops, { node: 'nobody' }).length, 0);
});

test('positions are deterministic: any order of groups, nodes and hops gives the same layout', () => {
  const hops = buildHops(streams, transcoders, jobs, nodes);
  const a = layout(groups, hops);
  const shuffled = [...groups].reverse().map((g) => ({ ...g, nodes: [...g.nodes].reverse() }));
  const b = layout(shuffled, [...hops].reverse());
  assert.deepEqual(b, a);
  // Columns left to right in stage order, nodes top to bottom in natural order (e2 before e10).
  assert.deepEqual(a.columns.map((c) => c.id), ['in', 'tc', 'rec', 'edge']);
  assert.ok(a.columns.every((c, i) => i === 0 || c.x > a.columns[i - 1].x));
  const edgeBoxes = a.boxes.filter((x) => x.group === 'edge').map((x) => x.node);
  assert.deepEqual(edgeBoxes, ['e1', 'e2', 'e10']);
  assert.ok(a.boxes.filter((x) => x.group === 'edge').every((x, i, l) => i === 0 || x.y > l[i - 1].y));
  // Every edge has a path; every box lies inside its column.
  assert.equal(a.edges.length, 4);
  for (const e of a.edges) assert.match(e.d, /^M [\d.]+ [\d.]+ C /);
  for (const x of a.boxes) {
    const c = a.columns.find((c) => c.id === x.group)!;
    assert.ok(x.x >= c.x && x.x + x.w <= c.x + c.w && x.y >= c.y && x.y + x.h <= c.y + c.h);
  }
  // The same input twice is the same output.
  assert.deepEqual(layout(groups, hops), a);
});

test('flows between the same two slots are bundled, with the sum of their bitrate and the worst state', () => {
  const mk = (stream: string, bps: number, state: Hop['state']): Hop => ({ stream, stage: 'transcode', from: { group: 'in', node: 'i1' }, to: { group: 'tc', node: 't1' }, bps, state, job: `transcode:${stream}` });
  const l = layout(groups, [mk('a', 1e6, 'ok'), mk('b', 2e6, 'warn'), mk('c', 3e6, 'ok')]);
  assert.equal(l.edges.length, 1);
  assert.equal(l.edges[0].count, 3);
  assert.equal(l.edges[0].bps, 6e6);
  assert.equal(l.edges[0].state, 'warn');
  assert.deepEqual(l.edges[0].streams, ['a', 'b', 'c']);
});

test('64 nodes and 500 flows: aggregated per group pair the picture has one edge per pair and loses no flow', () => {
  const gs: TopoGroup[] = [
    { id: 'in', roles: ['ingest'], nodes: Array.from({ length: 16 }, (_, i) => `i${i}`) },
    { id: 'tc', roles: ['transcode'], nodes: Array.from({ length: 16 }, (_, i) => `t${i}`) },
    { id: 'rec', roles: ['dvr'], nodes: Array.from({ length: 16 }, (_, i) => `r${i}`) },
    { id: 'edge', roles: ['deliver'], nodes: Array.from({ length: 16 }, (_, i) => `e${i}`) },
  ];
  const hops: Hop[] = [];
  for (let n = 0; n < 500; n++) {
    const from = { group: 'in', node: `i${n % 16}` };
    const stage = (['transcode', 'dvr', 'deliver'] as const)[n % 3];
    const to = stage === 'transcode' ? { group: 'tc', node: `t${(n * 7) % 16}` } : stage === 'dvr' ? { group: 'rec', node: `r${(n * 5) % 16}` } : { group: 'edge', node: null };
    hops.push({ stream: `s${n}`, stage, from, to, bps: 1e6 + n, state: n % 50 === 0 ? 'bad' : 'ok', job: `j${n}` });
  }
  const detailed = layout(gs, hops);
  const grouped = layout(gs, hops, { aggregate: true });
  assert.equal(detailed.boxes.length, 64);
  assert.ok(detailed.edges.length > grouped.edges.length);
  // At most one edge per ordered pair of groups, and every flow counted exactly once.
  assert.ok(grouped.edges.length <= 3);
  assert.equal(grouped.edges.reduce((n, e) => n + e.count, 0), 500);
  assert.equal(detailed.edges.reduce((n, e) => n + e.count, 0), 500);
  assert.equal(grouped.edges.reduce((n, e) => n + e.bps, 0), hops.reduce((n, h) => n + h.bps, 0));
  assert.ok(grouped.edges.every((e) => e.state === 'bad'));
  assert.equal(grouped.aggregated, true);
  // An aggregated edge stands for every hop between its groups.
  const e = grouped.edges.find((x) => x.to.group === 'tc')!;
  assert.equal(hopsOfEdge(hops, e, true).length, e.count);
  // Deterministic at this size too.
  assert.deepEqual(layout(gs, [...hops].reverse(), { aggregate: true }), grouped);
});

test('aggregation switches on when zoomed out or with many flows', () => {
  assert.equal(shouldAggregate(10, 1), false);
  assert.equal(shouldAggregate(10, 0.5), true);
  assert.equal(shouldAggregate(201, 1), true);
});

test('stroke width grows with the bitrate and stays between 1.5 and 7', () => {
  assert.equal(strokeWidth(0), 1.5);
  assert.ok(strokeWidth(8e6) > strokeWidth(1e6));
  assert.equal(strokeWidth(1e12), 7);
});

test('touched slots: groups and nodes some edge ends in', () => {
  const l = layout(groups, buildHops(streams, transcoders, jobs, nodes));
  const t = touched(l.edges);
  assert.ok(t.has('in') && t.has('in/i1') && t.has('tc/t1') && t.has('edge'));
  assert.ok(!t.has('in/i3'));
});
