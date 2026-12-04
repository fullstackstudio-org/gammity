// The "Common changes" of the bulk editor page: each recipe is a preset of `edit` operations (or
// of a plain bulk action). The tests build the operations, run them on streams the way the server
// does (`applyOps`) and check the answers a form gives: errors, the streams a recipe leaves out and
// the UDP destinations with their clashes. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { applyOps } from '../src/lib/bulkedit.ts';
import { addressTemplate, initialValues, recipeOf, splitStreams, udpPlan, type RecipeValues } from '../src/lib/bulkrecipes.ts';

const recipe = (key: string, answers: RecipeValues = {}) => {
  const def = recipeOf(key);
  assert.ok(def, key);
  return def.build({ ...initialValues(def), ...answers }, { count: 3 });
};

const stream = (id: string, outputs: Record<string, unknown>[] = [], more: Record<string, unknown> = {}) => ({ id, inputs: [{ type: 'udp', id: 'main' }], outputs, ...more });
const run = (s: Record<string, unknown>, ops: ReturnType<typeof recipe>['operations'], n = 0) => applyOps(s, ops ?? [], { id: String(s.id), name: String(s.id), n });

test('previews on: one preview output per stream, with the options that were given', () => {
  const r = recipe('preview-on', { interval_s: '5', width: '320' });
  assert.deepEqual(r.errors, []);
  assert.deepEqual(r.operations, [{ op: 'add', target: 'outputs', value: { type: 'preview', id: 'preview', interval_s: 5, width: 320 } }]);
  const after = run(stream('a'), r.operations);
  assert.deepEqual(after.outputs, [{ type: 'preview', id: 'preview', interval_s: 5, width: 320 }]);
});

test('previews on: defaults are left out, and on demand has no interval', () => {
  assert.deepEqual(recipe('preview-on').operations, [{ op: 'add', target: 'outputs', value: { type: 'preview', id: 'preview' } }]);
  const demand = recipe('preview-on', { mode: 'on_demand', interval_s: '5' });
  assert.deepEqual(demand.operations, [{ op: 'add', target: 'outputs', value: { type: 'preview', id: 'preview', mode: 'on_demand' } }]);
  assert.match(recipe('preview-on', { width: '5' }).errors[0], /Picture width/);
  assert.match(recipe('preview-on', { interval_s: 'x' }).errors[0], /Seconds between pictures/);
});

test('previews on: streams that have a preview already are left out with a reason', () => {
  const config = { streams: [stream('a'), stream('b', [{ type: 'preview', id: 'p' }]), stream('c', [{ type: 'preview', id: 'preview', enabled: false }])] };
  const { keep, skipped } = splitStreams(config, ['a', 'b', 'c'], recipe('preview-on'));
  assert.deepEqual(keep, ['a']);
  assert.deepEqual(skipped.map((s) => s.id), ['b', 'c']);
  assert.match(skipped[0].reason, /already/);
  assert.match(skipped[1].reason, /turned off/);
});

test('previews off removes every preview output', () => {
  const r = recipe('preview-off');
  const after = run(stream('a', [{ type: 'preview', id: 'p' }, { type: 'udp', id: 'u' }]), r.operations);
  assert.deepEqual(after.outputs, [{ type: 'udp', id: 'u' }]);
});

test('HLS and HTTP-TS: add with an id and options, remove by kind', () => {
  assert.deepEqual(recipe('hls-add', { segment_s: '4', window: '6' }).operations, [{ op: 'add', target: 'outputs', value: { type: 'hls', id: 'hls', segment_s: 4, window: 6 } }]);
  assert.match(recipe('hls-add', { id: ' ' }).errors[0], /Output id/);
  assert.deepEqual(recipe('http-ts-add', { path: '/live/{stream.id}', max_clients: '50' }).operations, [
    { op: 'add', target: 'outputs', value: { type: 'http_ts', id: 'http', path: '/live/{stream.id}', max_clients: 50 } },
  ]);
  const gone = run(stream('a', [{ type: 'hls', id: 'hls' }, { type: 'http_ts', id: 't' }]), recipe('hls-remove').operations);
  assert.deepEqual(gone.outputs, [{ type: 'http_ts', id: 't' }]);
  assert.deepEqual(recipe('http-ts-remove').operations, [{ op: 'remove', target: 'outputs', match: { type: 'http_ts' } }]);
  const withPath = run(stream('news'), recipe('http-ts-add', { path: '/live/{stream.id}' }).operations);
  assert.equal((withPath.outputs as { path: string }[])[0].path, '/live/news');
});

test('UDP multicast: the port counts up per stream by default', () => {
  const r = recipe('udp-add', { address: '239.1.0.1', port: '5000' });
  assert.deepEqual(r.errors, []);
  assert.deepEqual(r.operations, [{ op: 'add', target: 'outputs', value: { type: 'udp', id: 'udp', address: '239.1.0.1', port: '{5000+n}' } }]);
  const ports = [0, 1, 2].map((n) => (run(stream('s' + n), r.operations, n).outputs as { port: number }[])[0].port);
  assert.deepEqual(ports, [5000, 5001, 5002]);
});

test('UDP multicast: the last number of the address can count up instead', () => {
  assert.equal(addressTemplate('239.1.0.10', 'address'), '239.1.0.{10+n}');
  assert.equal(addressTemplate('239.1.0.10', 'port'), '239.1.0.10');
  assert.equal(addressTemplate('239.1.0.{1+n}', 'address'), '239.1.0.{1+n}');
  const r = recipe('udp-add', { address: '239.1.0.10', port: '5000', step: 'address' });
  const addrs = [0, 1].map((n) => (run(stream('s' + n), r.operations, n).outputs as { address: string; port: number }[])[0]);
  assert.deepEqual(addrs, [
    { type: 'udp', id: 'udp', address: '239.1.0.10', port: 5000 },
    { type: 'udp', id: 'udp', address: '239.1.0.11', port: 5000 },
  ]);
});

test('UDP multicast: missing address, port or id are errors', () => {
  assert.match(recipe('udp-add', { port: '5000' }).errors.join(' '), /Address/);
  assert.match(recipe('udp-add', { address: '239.1.0.1' }).errors.join(' '), /Port/);
  assert.match(recipe('udp-add', { address: '239.1.0.1', port: '70000' }).errors.join(' '), /Port/);
  assert.match(recipe('udp-add', { address: '239.1.0.1', port: '5000', id: '' }).errors.join(' '), /Output id/);
});

test('UDP multicast: the plan shows each destination and finds clashes', () => {
  const config = { streams: [stream('a'), stream('b'), stream('c'), stream('d', [{ type: 'udp', id: 'u', address: '239.1.0.1', port: 5001 }])] };
  const values = { ...initialValues(recipeOf('udp-add')!), address: '239.1.0.1', port: '5000' };
  const rows = udpPlan(config, ['a', 'b', 'c'], values);
  assert.deepEqual(rows.map((r) => `${r.address}:${r.port}`), ['239.1.0.1:5000', '239.1.0.1:5001', '239.1.0.1:5002']);
  assert.equal(rows[0].clash, undefined);
  assert.match(rows[1].clash ?? '', /used by d/);
  // The same destination for every stream clashes with the first one.
  const same = udpPlan(config, ['a', 'b'], { ...values, step: 'none' });
  assert.equal(same[0].clash, undefined);
  assert.match(same[1].clash ?? '', /also used by a/);
  // A turned-off output does not count.
  const off = { streams: [stream('d', [{ type: 'udp', id: 'u', address: '239.1.0.1', port: 5001, enabled: false }])] };
  assert.equal(udpPlan(off, ['a', 'b'], values).find((r) => r.clash), undefined);
});

test('DVR: on with retention, off only for streams that record', () => {
  const on = recipe('dvr-on', { retention_h: '72', max_size_gb: '100' });
  assert.deepEqual(on.operations, [
    { op: 'set', path: 'dvr.enabled', value: true },
    { op: 'set', path: 'dvr.retention_h', value: 72 },
    { op: 'set', path: 'dvr.max_size_gb', value: 100 },
  ]);
  assert.deepEqual(run(stream('a'), on.operations).dvr, { enabled: true, retention_h: 72, max_size_gb: 100 });
  assert.match(recipe('dvr-on', { retention_h: '0' }).errors[0], /Keep recordings/);
  const config = { streams: [stream('a'), stream('b', [], { dvr: { enabled: true } }), stream('c', [], { dvr: { enabled: false } })] };
  const { keep, skipped } = splitStreams(config, ['a', 'b', 'c'], recipe('dvr-off'));
  assert.deepEqual(keep, ['b']);
  assert.deepEqual(skipped.map((s) => s.reason), ['it does not record', 'recording is off already']);
});

test('descrambling: a softcam on DVB inputs only, or all inputs, CI, none, follow', () => {
  const cam = recipe('descramble', { how: 'cam', cams: ['headend99'] });
  assert.deepEqual(cam.operations, [{ op: 'set', target: 'inputs', match: { type: 'dvb' }, path: 'descramble', value: { type: 'cam', cams: ['headend99'] } }]);
  const s = { id: 'a', inputs: [{ type: 'dvb', id: 'd' }, { type: 'udp', id: 'u' }] };
  assert.deepEqual((run(s, cam.operations).inputs as Record<string, unknown>[]).map((i) => i.descramble), [{ type: 'cam', cams: ['headend99'] }, undefined]);
  assert.match(recipe('descramble', { how: 'cam' }).errors[0], /softcam/);
  assert.deepEqual(recipe('descramble', { how: 'ci', scope: 'all' }).operations, [{ op: 'set', target: 'inputs', path: 'descramble', value: { type: 'ci' } }]);
  assert.deepEqual(recipe('descramble', { how: 'none' }).operations?.[0].value, { type: 'none' });
  assert.deepEqual(recipe('descramble', { how: 'follow' }).operations, [{ op: 'unset', target: 'inputs', match: { type: 'dvb' }, path: 'descramble' }]);
});

test('EPG: source and a channel per stream', () => {
  const r = recipe('epg', { source: 'xmltv-main', channel: '{stream.id}' });
  assert.deepEqual(r.errors, []);
  const after = run(stream('bbc1'), r.operations);
  assert.deepEqual(after.epg, { source: 'xmltv-main', channel: 'bbc1' });
  assert.match(recipe('epg', { channel: 'x' }).errors[0], /EPG source/);
  assert.equal(recipe('epg', { source: 's', channel: '{stream.name}', xmltv_id: 'x.{stream.id}' }).operations?.length, 3);
});

test('category sets or clears, tags and on/off are plain bulk actions', () => {
  assert.deepEqual(recipe('category', { category: 'News' }).operations, [{ op: 'set', path: 'category', value: 'News' }]);
  assert.deepEqual(recipe('category', { category: ' ' }).operations, [{ op: 'unset', path: 'category' }]);
  assert.deepEqual(recipe('tags', { mode: 'add_tags', tags: ['hd'] }).action, { action: 'add_tags', tags: ['hd'] });
  assert.match(recipe('tags', { mode: 'add_tags' }).errors[0], /Tags/);
  assert.deepEqual(recipe('tags', { mode: 'set_tags' }).errors, []);
  assert.deepEqual(recipe('enable').action, { action: 'enable' });
  assert.deepEqual(recipe('disable').action, { action: 'disable' });
  assert.equal(recipe('enable').operations, undefined);
});

test('align across servers: turn on sets who to align with and the delays that were given', () => {
  const r = recipe('align', { mode: 'on', min_s: '3', max_s: '45' });
  assert.deepEqual(r.errors, []);
  const after = run(stream('a'), r.operations);
  assert.deepEqual(after.align, { min_s: 3, max_s: 45 });
  assert.equal('with' in (after.align as object), false);
  assert.deepEqual(run(stream('a', [], { align: { with: ['edge'] } }), r.operations).align, { min_s: 3, max_s: 45 });
  assert.match(recipe('align', { mode: 'on' }).errors[0], /shortest or a longest delay/);
  const some = recipe('align', { mode: 'on', with: 'pick', servers: ['edge', 'n2'] });
  assert.deepEqual(run(stream('a'), some.operations).align, { with: ['edge', 'n2'] });
  assert.match(recipe('align', { mode: 'on', with: 'pick' }).errors[0], /pick at least one/);
  assert.match(recipe('align', { mode: 'on', min_s: '10', max_s: '5' }).errors[0], /more than the shortest/);
});

test('align across servers: change keeps what is not given and leaves out streams that do not align', () => {
  const r = recipe('align', { mode: 'change', max_s: '60' });
  assert.deepEqual(r.errors, []);
  const s = stream('a', [], { align: { with: ['edge'], min_s: 3 } });
  assert.deepEqual(run(s, r.operations).align, { with: ['edge'], min_s: 3, max_s: 60 });
  const { keep, skipped } = splitStreams({ streams: [s, stream('b')] }, ['a', 'b'], r);
  assert.deepEqual(keep, ['a']);
  assert.deepEqual(skipped, [{ id: 'b', reason: 'it does not align' }]);
  assert.match(recipe('align', { mode: 'change' }).errors[0], /shortest or a longest/);
});

test('align across servers: turn off removes the section from streams that have it', () => {
  const r = recipe('align', { mode: 'off' });
  assert.equal('align' in run(stream('a', [], { align: { min_s: 3 } }), r.operations), false);
  const { keep, skipped } = splitStreams({ streams: [stream('a', [], { align: {} }), stream('b')] }, ['a', 'b'], r);
  assert.deepEqual(keep, ['a']);
  assert.equal(skipped[0].reason, 'alignment is off already');
});
