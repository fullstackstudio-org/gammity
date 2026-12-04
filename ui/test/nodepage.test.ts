// The node page: finding and replacing the entry of a node in every spelling, and the small models its
// sections edit (what an upstream gives, the channels it takes, the grant of a downstream, dashboard
// access, capacity). Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  accessOf,
  accessProblem,
  capacityOf,
  ceilingOf,
  changedKeys,
  changeWords,
  downstreamProblems,
  grantOf,
  matchCount,
  neighborProblems,
  readEntry,
  replaceEntry,
  selectionWords,
  takeOf,
  takeWords,
  upstreamProblems,
  withAccess,
  withCapacity,
  withCeiling,
  withGrant,
  withTake,
} from '../src/lib/nodepage.ts';

type Obj = Record<string, unknown>;
const key = 'k'.repeat(40);

const config = (): Obj => ({
  nodes: [
    { id: 'origin', relation: 'upstream', url: 'https://o.test:8443', peer: 'edge', key: '***' },
    { id: 'origin', relation: 'downstream', key: '***' },
    { id: 'n2', relation: 'neighbor', url: 'https://n2.test:8443' },
  ],
  link: { upstreams: [{ id: 'old-up', url: 'https://u.test', peer: 'p', key: '***' }], peers: [{ id: 'old-peer', key: '***' }] },
  cluster: { nodes: [{ id: 'cn', url: 'https://cn.test' }] },
  ui: { servers: [{ name: 'north', url: 'https://north.test', token: '***' }] },
});

const row = (id: string, relation: string, spelling: string) => ({ id, relation, spelling });

test('the entry of a node is found at its own place, in every spelling', () => {
  const c = config();
  assert.equal(readEntry(c, row('origin', 'upstream', 'nodes'))?.relation, 'upstream');
  assert.equal(readEntry(c, row('origin', 'downstream', 'nodes'))?.relation, 'downstream');
  assert.equal(readEntry(c, row('old-up', 'upstream', 'link.upstreams'))?.url, 'https://u.test');
  assert.equal(readEntry(c, row('old-peer', 'downstream', 'link.peers'))?.id, 'old-peer');
  assert.equal(readEntry(c, row('cn', 'neighbor', 'cluster.nodes'))?.url, 'https://cn.test');
  // A managed server of `ui.servers` is named by `name`.
  assert.equal(readEntry(c, row('north', 'managed', 'ui.servers'))?.url, 'https://north.test');
  assert.equal(readEntry(c, row('missing', 'upstream', 'nodes')), null);
  assert.equal(readEntry(c, row('origin', 'upstream', 'link.upstreams')), null);
});

test('replacing an entry changes only that entry and leaves the config it was given alone', () => {
  const c = config();
  const entry = { ...(readEntry(c, row('origin', 'upstream', 'nodes')) as Obj), url: 'https://new.test:8443' };
  const next = replaceEntry(c, row('origin', 'upstream', 'nodes'), entry) as { nodes: Obj[] };
  assert.equal(next.nodes[0].url, 'https://new.test:8443');
  assert.equal(next.nodes[1].relation, 'downstream');
  assert.equal(((c.nodes as Obj[])[0] as Obj).url, 'https://o.test:8443');
  assert.equal(replaceEntry(c, row('gone', 'upstream', 'nodes'), entry), null);
  const old = replaceEntry(c, row('old-peer', 'downstream', 'link.peers'), { id: 'old-peer', key: '***', max_streams: 5 }) as { link: { peers: Obj[] } };
  assert.equal(old.link.peers[0].max_streams, 5);
});

test('the ceiling is written sparsely: nothing when it changes nothing', () => {
  const entry: Obj = { id: 'o', url: 'u', mirror: { dvr: 'proxy', epg: false } };
  assert.deepEqual(ceilingOf({ id: 'o' }), { meta: true, epg: true, preview: true, archive: 'copy' });
  assert.deepEqual(ceilingOf(entry), { meta: true, epg: false, preview: true, archive: 'relay' });
  assert.deepEqual(ceilingOf({ mirror: { dvr: 'off' } }).archive, 'off');
  const open = withCeiling(entry, { meta: true, epg: true, preview: true, archive: 'copy' });
  assert.equal('mirror' in open, false);
  assert.deepEqual(withCeiling({ id: 'o' }, { meta: false, epg: true, preview: true, archive: 'off' }).mirror, { dvr: 'off', meta: false });
  assert.equal(withCeiling(entry, ceilingOf(entry)).url, 'u');
});

test('take: none writes nothing, a selection and its leftovers round-trip, the fields the page does not show stay', () => {
  assert.equal(takeOf({}).mode, 'none');
  const none = withTake({ id: 'o', take: { streams: 'all' } }, { ...takeOf({}), mode: 'none' });
  assert.equal('take' in none, false);
  const sel = withTake(
    { id: 'o', take: { streams: 'all', on_demand: false, outputs: [{ type: 'hls', id: 'h' }] } },
    { mode: 'selection', selection: { ids: ['a'], categories: [], tags: ['hd'] }, exclude: { ids: ['b'], categories: [], tags: [] }, failover: ['other'], enabled: true },
  );
  const take = sel.take as Obj;
  assert.deepEqual(take.streams, { ids: ['a'], tags: ['hd'] });
  assert.deepEqual(take.exclude, { ids: ['b'] });
  assert.deepEqual(take.failover, ['other']);
  assert.equal(take.on_demand, false);
  assert.ok(Array.isArray(take.outputs));
  const back = takeOf(sel);
  assert.equal(back.mode, 'selection');
  assert.deepEqual(back.selection.ids, ['a']);
  assert.equal(takeOf(withTake(sel, { ...back, enabled: false })).enabled, false);
  assert.equal(takeOf({ take: { streams: 'all' } }).mode, 'all');
  assert.match(takeWords({ ...back, mode: 'selection', selection: { ids: [], categories: [], tags: [] } }), /at least one/);
});

test('the grant of a downstream leaves out its defaults and reads them back', () => {
  const plain = grantOf({ id: 'e', key: '***' });
  assert.equal(plain.see, 'linked');
  assert.equal(plain.maxStreams, 1000);
  assert.deepEqual(plain.share, ['ts', 'meta', 'epg', 'preview', 'dvr']);
  const narrowed = withGrant({ id: 'e', key: '***', streams: 'all', max_streams: 5 }, { ...plain, see: 'selection', selection: { ids: ['npo1'], categories: [], tags: [] } });
  assert.deepEqual(narrowed.streams, { ids: ['npo1'] });
  // The grant carries the default of 1000, so the old explicit 5 is gone with it.
  assert.equal('max_streams' in narrowed, false);
  const back = grantOf(narrowed);
  assert.equal(back.see, 'selection');
  const dflt = withGrant(narrowed, { ...back, see: 'linked', maxStreams: 1000 });
  assert.equal('streams' in dflt, false);
  assert.equal('max_streams' in dflt, false);
  assert.equal('share' in dflt, false);
  const live = withGrant(dflt, { ...plain, share: ['dvr', 'ts'], allow: ['10.0.0.0/8'], maxStreams: 3 });
  assert.deepEqual(live.share, ['ts', 'dvr']);
  assert.deepEqual(live.allow, ['10.0.0.0/8']);
  assert.equal(live.max_streams, 3);
});

test('dashboard access: a managed server keeps it on the entry, every other relation in `manage`', () => {
  const managed = { name: 'north', url: 'https://north.test', token: '***' };
  const a = accessOf(managed, 'managed');
  assert.equal(a.on, true);
  assert.equal(a.token.kind, 'stored');
  assert.equal(withAccess(managed, 'managed', { ...a, url: ' https://n2.test ' }).url, 'https://n2.test');
  assert.equal('token' in withAccess(managed, 'managed', { ...a, token: { kind: 'none' } }), false);
  const node = { id: 'o', relation: 'upstream' };
  assert.equal(accessOf(node, 'upstream').on, false);
  const on = withAccess(node, 'upstream', { on: true, url: 'https://o.test:8000', name: 'Origin', token: { kind: 'typed', value: 'secret' } });
  assert.deepEqual(on.manage, { url: 'https://o.test:8000', name: 'Origin', token: 'secret' });
  const kept = withAccess(on, 'upstream', { ...accessOf({ manage: { token: '***' } }, 'upstream'), url: 'https://o.test:8000', name: '' });
  assert.deepEqual(kept.manage, { url: 'https://o.test:8000', token: '***' });
  assert.equal('manage' in withAccess(on, 'upstream', { ...accessOf(on, 'upstream'), on: false }), false);
  assert.match(accessProblem({ on: true, url: 'o.test', name: '', token: { kind: 'none' } }, 'upstream') ?? '', /not an address/);
  assert.match(accessProblem({ on: true, url: '', name: '', token: { kind: 'none' } }, 'upstream') ?? '', /Enter the address/);
  assert.equal(accessProblem({ on: true, url: '', name: '', token: { kind: 'none' } }, 'neighbor'), null);
  assert.equal(accessProblem({ on: false, url: 'x', name: '', token: { kind: 'none' } }, 'upstream'), null);
});

test('declared capacity is written only for the limits that are set', () => {
  assert.deepEqual(capacityOf({}), { cpu: null, dvr_gb: null, mbps_in: null, mbps_out: null, sessions: null });
  const set = withCapacity({ id: 'n' }, { cpu: 8, dvr_gb: null, mbps_in: null, mbps_out: 1000, sessions: null });
  assert.deepEqual(set.capacity, { cpu: 8, mbps_out: 1000 });
  assert.equal('capacity' in withCapacity(set, capacityOf({})), false);
});

test('what blocks a save is named per relation', () => {
  assert.deepEqual(upstreamProblems({ url: 'https://o.test:8443', peer: 'edge', key: '***' }), {});
  assert.ok(upstreamProblems({ url: 'http://o.test:8443', peer: 'edge', key: '***' }).url);
  assert.ok(upstreamProblems({ url: 'https://o.test:8443', peer: '', key: '***' }).peer);
  assert.ok(upstreamProblems({ url: 'https://o.test:8443', peer: 'edge', key: 'short' }).key);
  assert.ok(upstreamProblems({ url: 'https://o.test:8443', peer: 'edge', key, take: { streams: {} } }).take);
  assert.deepEqual(downstreamProblems({ key }), {});
  assert.ok(downstreamProblems({ key, streams: {} }).streams);
  assert.ok(downstreamProblems({ key, share: [] }).share);
  assert.ok(neighborProblems({ url: '' }).url);
  assert.deepEqual(neighborProblems({ url: 'https://n2.test:8443' }), {});
});

test('the bar counts the keys that differ from the saved entry', () => {
  const saved: Obj = { id: 'o', url: 'u', mirror: { dvr: 'off' } };
  assert.deepEqual(changedKeys(saved, { ...saved }), []);
  assert.deepEqual(changedKeys(saved, { id: 'o', url: 'v', take: { streams: 'all' } }), ['mirror', 'take', 'url']);
  assert.equal(changeWords(1), '1 unsaved change');
  assert.equal(changeWords(3), '3 unsaved changes');
});

test('a selection is described, and counted against the channels', () => {
  assert.equal(selectionWords({ ids: ['a', 'b'], categories: ['news'], tags: [] }), '2 ids, 1 category');
  assert.equal(selectionWords({ ids: [], categories: [], tags: [] }), 'nothing');
  const channels = [{ id: 'a', category: 'news' }, { id: 'b', tags: ['hd'] }, { id: 'c' }];
  assert.equal(matchCount({ ids: ['c'], categories: ['news'], tags: ['hd'] }, channels), 3);
  assert.equal(matchCount({ ids: [], categories: [], tags: [] }, channels), 0);
});
