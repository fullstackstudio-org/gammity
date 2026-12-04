// The row model of the Nodes list: one row per relation with its state in words, the mutual link as
// one row with two badges, the order and filters, the warnings, the older-spelling banner and the
// config edits behind the row actions. The addresses of the old Cluster pages are checked too.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { NodeRow } from '../src/lib/api-types.ts';
import { NODES_CLUSTER_TABS, nodesTabs, redirectLegacy, railOf } from '../src/lib/nav.ts';
import {
  chipCounts,
  editEntry,
  groupRows,
  inFilter,
  legacySentence,
  listModels,
  maintenanceLine,
  rowModel,
  rowState,
  warningsOf,
} from '../src/lib/nodes.ts';

const base = { roles: [], spelling: 'nodes', summary: '', this_server: false };

const upstream = (extra: Partial<NodeRow> = {}, live: Record<string, unknown> = {}): NodeRow =>
  ({ ...base, id: 'origin', relation: 'upstream', state: 'up', address: 'https://origin.test:8443', live: { kind: 'upstream', state: 'up', streams: 12, pulls: 12, clock_skew_ms: 3, ...live }, ...extra }) as NodeRow;
const downstream = (extra: Partial<NodeRow> = {}, live: Record<string, unknown> = {}): NodeRow =>
  ({ ...base, id: 'edge-1', relation: 'downstream', state: 'active', live: { kind: 'downstream', usable: true, sessions: 2, bytes: 1_500_000, ...live }, ...extra }) as NodeRow;
const neighbor = (extra: Partial<NodeRow> = {}, live: Record<string, unknown> = {}): NodeRow =>
  ({
    ...base,
    id: 'n2',
    relation: 'neighbor',
    state: 'up',
    roles: ['deliver'],
    zone: 'ams',
    version: '0.8.1',
    address: 'https://n2.test:8443',
    live: { kind: 'neighbor', state: 'up', maintenance: {}, shared: true, load: { cpu_percent: 30, sessions: 10 }, capacity: { sessions: 100 }, ...live },
    ...extra,
  }) as NodeRow;
const managed = (extra: Partial<NodeRow> = {}, live: Record<string, unknown> = {}): NodeRow =>
  ({ ...base, id: 'studio', relation: 'managed', state: 'up', spelling: 'ui.servers', manage: { url: 'https://studio.test:8000', has_token: true }, live: { kind: 'managed', reachable: true, streams: 40, off_air: 2, ...live }, ...extra }) as NodeRow;

test('an upstream says what it does in words: connected, pulling, key refused, unreachable', () => {
  assert.deepEqual(rowState(upstream()), { mark: 'onair', word: 'Pulling 12 channels', reason: null, bad: false });
  assert.equal(rowState(upstream({}, { pulls: 0 })).word, 'Connected');
  assert.equal(rowState(upstream({}, { pulls: 1 })).word, 'Pulling 1 channel');
  const refused = rowState(upstream({ state: 'unauthorized', state_reason: 'The key was refused.' }));
  assert.deepEqual([refused.mark, refused.word, refused.bad], ['error', 'Key refused', true]);
  assert.equal(rowState(upstream({ state: 'down' })).word, 'Unreachable');
  assert.equal(rowState(upstream({ state: 'disabled' })).mark, 'off');
});

test('a downstream is pulling, not pulling or has an unusable key', () => {
  assert.equal(rowState(downstream()).word, 'Pulling 2 channels');
  assert.equal(rowState(downstream({ state: 'idle' })).word, 'Not pulling');
  assert.equal(rowState(downstream({ state: 'unusable' })).bad, true);
});

test('a neighbor is in sync, out of sync, in maintenance with progress, or this server', () => {
  assert.equal(rowState(neighbor()).word, 'In sync');
  assert.equal(rowState(neighbor({}, { shared: null })).word, 'Up');
  const out = rowState(neighbor({}, { shared: false }));
  assert.deepEqual([out.word, out.bad], ['Out of sync', true]);
  const maint = rowState(neighbor({ state: 'draining' }, { maintenance: { active: true, streams: 12, moved: 8 } }));
  assert.equal(maint.word, 'Maintenance: moved 8 of 12');
  assert.equal(rowState(neighbor({ this_server: true })).word, 'This server');
  assert.equal(rowState(neighbor({ state: 'down' })).bad, true);
});

test('a managed server is reachable, unreachable or still being checked', () => {
  assert.equal(rowState(managed()).word, 'Reachable');
  assert.equal(rowState(managed({ state: 'unreachable' })).bad, true);
  assert.equal(rowState(managed({ state: 'unknown' })).word, 'Checking');
});

test('an upstream and a downstream with the same id are one row with two relations', () => {
  const groups = groupRows([upstream({ id: 'repair' }), downstream({ id: 'repair' }), downstream({ id: 'solo' })]);
  assert.equal(groups.length, 2);
  const mutual = groups.find((g) => g.id === 'repair')!;
  assert.deepEqual(mutual.rows.map((r) => r.relation), ['upstream', 'downstream']);
  const model = rowModel(mutual);
  assert.deepEqual(model.relations, ['upstream', 'downstream']);
  assert.equal(model.states.length, 2);
  // Another relation with the same id stays a row of its own.
  assert.equal(groupRows([neighbor({ id: 'x' }), managed({ id: 'x' })]).length, 2);
});

test('the worst state of a mutual link leads the row', () => {
  const model = rowModel(groupRows([upstream({ id: 'a' }), downstream({ id: 'a', state: 'unusable' })])[0]);
  assert.equal(model.state.mark, 'error');
});

test('the list shows this server first, then neighbors, upstreams, downstreams and managed servers', () => {
  const rows = [managed(), downstream(), upstream(), neighbor({ id: 'n3' }), neighbor({ id: 'n1', this_server: true })];
  const ids = groupRows(rows).map((g) => g.id);
  assert.deepEqual(ids, ['n1', 'n3', 'origin', 'edge-1', 'studio']);
});

test('filter chips count a mutual link under both relations and filter the rows', () => {
  const groups = groupRows([upstream({ id: 'r' }), downstream({ id: 'r' }), neighbor(), managed()]);
  assert.deepEqual(chipCounts(groups), { upstream: 1, downstream: 1, neighbor: 1, managed: 1 });
  assert.equal(inFilter(groups.find((g) => g.id === 'r')!, 'downstream'), true);
  assert.equal(inFilter(groups.find((g) => g.id === 'r')!, 'neighbor'), false);
  const overview = { self: { cluster: true }, legacy: { peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 }, nodes: [upstream({ id: 'r' }), downstream({ id: 'r' }), neighbor(), managed()] };
  assert.equal(listModels(overview, null).length, 3);
  assert.deepEqual(listModels(overview, 'upstream').map((m) => m.id), ['r']);
  assert.deepEqual(listModels(overview, 'managed').map((m) => m.id), ['studio']);
});

test('the facts line has what flows, roles, zone and version; a neighbor has load bars', () => {
  const up = rowModel(groupRows([upstream({ version: '0.8.1' })])[0]);
  assert.deepEqual(up.facts, ['12 channels in use', 'gammity 0.8.1']);
  const nb = rowModel(groupRows([neighbor()])[0]);
  assert.deepEqual(nb.facts, ['deliver', 'Zone ams', 'gammity 0.8.1']);
  assert.deepEqual(nb.bars.map((b) => b.key), ['cpu', 'bandwidth', 'sessions']);
  assert.equal(rowModel(groupRows([managed()])[0]).facts[0], '40 channels, 2 off air');
  // A node with dashboard access gets the other server's own numbers.
  const summary = new Map([['origin', { name: 'origin', url: '', local: false, reachable: true, streams_total: 30, streams_error: 1 }]]);
  const withManage = rowModel(groupRows([upstream({ manage: { url: 'https://origin.test:8000', has_token: true } })])[0], summary as never);
  assert.ok(withManage.facts.includes('30 channels, 1 with errors'));
  assert.equal(withManage.dashboard, 'https://origin.test:8000');
});

test('the facts line says how long a server has been up, before its version', () => {
  assert.deepEqual(rowModel(groupRows([neighbor({ uptime_s: 3 * 86400 + 4 * 3600 })])[0]).facts, ['deliver', 'Zone ams', 'Up 3 d 4 h', 'gammity 0.8.1']);
  assert.ok(rowModel(groupRows([managed({ uptime_s: 90 })])[0]).facts.includes('Up 1 min'));
  // Nothing reported, nothing said; zero is a server that just started.
  assert.equal(rowModel(groupRows([neighbor()])[0]).facts.some((f) => f.startsWith('Up ')), false);
  assert.ok(rowModel(groupRows([neighbor({ uptime_s: 0 })])[0]).facts.includes('Up 0 s'));
  // A node with dashboard access that reports nothing itself takes the number of its summary.
  const summary = new Map([['origin', { name: 'origin', url: '', local: false, reachable: true, uptime_s: 7200 }]]);
  assert.ok(rowModel(groupRows([upstream({ manage: { url: 'https://origin.test:8000', has_token: true } })])[0], summary as never).facts.includes('Up 2 h'));
  const unreachable = new Map([['origin', { name: 'origin', url: '', local: false, reachable: false, uptime_s: 7200 }]]);
  assert.equal(rowModel(groupRows([upstream()])[0], unreachable as never).facts.some((f) => f.startsWith('Up ')), false);
});

test('maintenance is offered for neighbors other than this server', () => {
  assert.equal(rowModel(groupRows([neighbor()])[0]).canMaintain, true);
  assert.equal(rowModel(groupRows([neighbor({ this_server: true })])[0]).canMaintain, false);
  assert.equal(rowModel(groupRows([upstream()])[0]).canMaintain, false);
  assert.equal(rowModel(groupRows([neighbor({ state: 'draining' }, { maintenance: { active: true } })])[0]).inMaintenance, true);
});

test('warnings name the server and what is wrong; a healthy list has none', () => {
  const overview = (nodes: NodeRow[]) => ({ self: { cluster: false }, legacy: { peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 }, nodes });
  assert.deepEqual(warningsOf(overview([upstream(), neighbor()])), []);
  const w = warningsOf(overview([upstream({ state: 'unauthorized' }), neighbor({}, { shared: false }), upstream({ id: 'skewed' }, { clock_skew_ms: 7400 })]));
  assert.equal(w.length, 3);
  assert.ok(w[0].startsWith('origin: Key refused'));
  assert.ok(w.some((x) => x.startsWith('n2: Out of sync')));
  assert.ok(w.some((x) => x.startsWith('skewed: clock differs by 7.4 s')));
  assert.deepEqual(warningsOf(null), []);
});

test('the banner counts servers written the older way', () => {
  assert.equal(legacySentence({ peers: 1, upstreams: 1, mirrors: 1, cluster_nodes: 0, servers: 1 }), '3 servers are written the older way.');
  assert.equal(legacySentence({ peers: 0, upstreams: 1, mirrors: 0, cluster_nodes: 0, servers: 0 }), '1 server is written the older way.');
  assert.equal(legacySentence({ peers: 0, upstreams: 0, mirrors: 2, cluster_nodes: 0, servers: 0 }), '2 mirror rules are written the older way.');
  assert.equal(legacySentence({ peers: 0, upstreams: 0, mirrors: 0, cluster_nodes: 0, servers: 0 }), null);
});

test('removing and turning off edit the entry in the spelling it is written in', () => {
  const config = {
    link: { upstreams: [{ id: 'origin', url: 'x' }, { id: 'b' }], peers: [{ id: 'edge-1' }] },
    cluster: { nodes: [{ id: 'n2' }] },
    ui: { servers: [{ name: 'studio', url: 'u' }] },
    nodes: [{ relation: 'upstream', id: 'new', url: 'y' }, { relation: 'downstream', id: 'new' }],
  };
  const frozen = JSON.stringify(config);
  const removed = editEntry(config, upstream({ spelling: 'link.upstreams' }), { remove: true }) as typeof config;
  assert.deepEqual(removed.link.upstreams, [{ id: 'b' }]);
  assert.equal(JSON.stringify(config), frozen, 'the input is not changed');
  const off = editEntry(config, upstream({ spelling: 'link.upstreams', id: 'b' }), { enabled: false }) as typeof config;
  assert.deepEqual(off.link.upstreams[1], { id: 'b', enabled: false });
  const on = editEntry(off, upstream({ spelling: 'link.upstreams', id: 'b' }), { enabled: true }) as typeof config;
  assert.deepEqual(on.link.upstreams[1], { id: 'b' });
  // An emptied list takes its section with it.
  const noPeers = editEntry({ link: { peers: [{ id: 'edge-1' }] } }, downstream({ spelling: 'link.peers' }), { remove: true });
  assert.deepEqual(noPeers, {});
  assert.deepEqual((editEntry(config, managed(), { remove: true }) as typeof config).ui, undefined);
  assert.deepEqual((editEntry(config, neighbor({ spelling: 'cluster.nodes' }), { remove: true }) as { cluster: unknown }).cluster, {});
  // In `nodes[]` the relation tells the two entries of one id apart.
  const pair = editEntry(config, downstream({ id: 'new', spelling: 'nodes' }), { remove: true }) as typeof config;
  assert.deepEqual(pair.nodes, [{ relation: 'upstream', id: 'new', url: 'y' }]);
  // Gone from the config, or no off switch: nothing to write.
  assert.equal(editEntry(config, upstream({ spelling: 'link.upstreams', id: 'missing' }), { remove: true }), null);
  assert.equal(editEntry(config, managed(), { enabled: false }), null);
});

test('the Nodes rail item is lit on its own address; the old Cluster and Servers addresses are no pages any more', () => {
  assert.equal(railOf('/nodes'), 'nodes');
  for (const p of ['/cluster', '/servers']) assert.equal(railOf(p), null, p);
});

test('the cluster tabs moved under Nodes and their old addresses redirect', () => {
  const moved: [string, string][] = [
    ['/cluster/topology', '/nodes/topology'],
    ['/cluster/jobs', '/nodes/jobs'],
    ['/cluster/dvr', '/nodes/dvr'],
    ['/cluster/balancer', '/nodes/balancer'],
    ['/cluster/shared', '/nodes/shared'],
    ['/cluster/settings', '/nodes/settings'],
  ];
  for (const [old, now] of moved) {
    assert.equal(redirectLegacy(old), now);
    assert.equal(redirectLegacy(now), null, `${now} is final`);
    assert.ok((NODES_CLUSTER_TABS as readonly string[]).includes(now.split('/')[2]));
  }
  // The screens that Nodes replaced: every old address lands on the list, also an unknown tab and a trailing slash.
  for (const old of ['/cluster', '/cluster/', '/cluster/nodes', '/cluster/link', '/cluster/whatever', '/servers']) assert.equal(redirectLegacy(old), '/nodes', old);
  assert.equal(redirectLegacy('/nodes'), null);
});

test('the Nodes tabs: the list alone, and with a cluster the cluster views', () => {
  assert.deepEqual(nodesTabs(null, false).map((t) => t.label), ['Nodes']);
  const tabs = nodesTabs('jobs', true);
  assert.deepEqual(tabs.map((t) => t.label), ['Nodes', 'Topology', 'Jobs', 'Archives', 'Balancer', 'Alignment', 'Shared configuration', 'Settings']);
  assert.equal(tabs.find((t) => t.active)?.key, 'jobs');
  assert.equal(nodesTabs(null, true)[0].active, true);
  assert.equal(tabs[0].href, '#/nodes');
  assert.equal(tabs[1].href, '#/nodes/topology');
});

test('the line under a maintenance state adds only what the state does not say', () => {
  const moving = neighbor({ state: 'draining' }, { maintenance: { active: true, streams: 12, moved: 8, moving: 2, blocked: [{ stream: 'a' }, { stream: 'b' }] } });
  assert.equal(rowState(moving).word, 'Maintenance: moved 8 of 12');
  assert.equal(maintenanceLine(moving), '2 moving, 2 cannot move');
  // Nothing more to say: no second "moved 8 of 12".
  assert.equal(maintenanceLine(neighbor({ state: 'draining' }, { maintenance: { active: true, streams: 12, moved: 12 } })), null);
  assert.equal(maintenanceLine(neighbor()), null);
});
