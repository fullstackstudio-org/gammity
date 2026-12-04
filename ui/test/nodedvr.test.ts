// Recording on one server (task 13): the form model of the `dvr` policy of a node, days against hours, what a
// change stops or starts, what the cluster says the node holds, and the starting policy of the wizard.
// Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ClusterDvr } from '../src/lib/api-types.ts';
import {
  clusterFallback,
  daysOfHours,
  effectOf,
  fallbackChoices,
  hoursOfDays,
  oldestWords,
  parseDays,
  patchRecording,
  recordedCount,
  recordingNotes,
  recordingOf,
  recordingProblem,
  retentionWords,
  spaceWords,
  startingPolicy,
  withRecording,
  type RecordingChannel,
} from '../src/lib/nodedvr.ts';

type Obj = Record<string, unknown>;
const node: Obj = { id: 'n1', url: 'https://n1.test:8443', roles: ['dvr'] };

const channels: RecordingChannel[] = [
  { id: 'news1', tags: ['important'], dvr: { enabled: true } },
  { id: 'news2', tags: ['important'], dvr: {} },
  { id: 'cams', category: 'cams', dvr: { enabled: true } },
  { id: 'sport', tags: ['hd'], dvr: { enabled: false } },
  { id: 'live-only', tags: ['important'] },
];

test('nothing written is the default: every channel, no ceiling, exchange on, follow the cluster', () => {
  assert.deepEqual(recordingOf(node), { record: 'all', selection: { ids: [], categories: [], tags: [] }, days: null, storageSync: true, fallback: 'inherit' });
  // Writing the defaults back leaves no `dvr` at all.
  assert.deepEqual(withRecording({ ...node, dvr: { record: 'none' } }, recordingOf(node)), node);
});

test('retention is typed in days and stored in hours', () => {
  assert.equal(hoursOfDays(5), 120);
  assert.equal(hoursOfDays(1.5), 36);
  assert.equal(hoursOfDays(0.01), 1);
  assert.equal(daysOfHours(120), 5);
  assert.equal(daysOfHours(36), 1.5);
  assert.equal(daysOfHours(25), 1.04);
  const written = patchRecording(node, { days: 5 });
  assert.deepEqual(written.dvr, { retention_h: 120 });
  assert.equal(recordingOf(written).days, 5);
  assert.deepEqual(patchRecording(written, { days: null }), node);
});

test('days are read from what is typed: empty is no ceiling, anything but a positive number is refused', () => {
  assert.equal(parseDays(''), null);
  assert.equal(parseDays('  '), null);
  assert.equal(parseDays('5'), 5);
  assert.equal(parseDays('2,5'), 2.5);
  assert.ok(Number.isNaN(parseDays('abc')));
  assert.ok(Number.isNaN(parseDays('0')));
  assert.ok(Number.isNaN(parseDays('-3')));
  assert.ok(Number.isNaN(parseDays('999999999999')));
});

test('record: all writes nothing, none writes the keyword, a selection writes its lists', () => {
  assert.deepEqual(patchRecording(node, { record: 'none' }).dvr, { record: 'none' });
  const picked = patchRecording(node, { record: 'selection', selection: { ids: [], categories: ['cams'], tags: ['important'] } });
  assert.deepEqual(picked.dvr, { record: { categories: ['cams'], tags: ['important'] } });
  assert.deepEqual(recordingOf(picked).selection, { ids: [], categories: ['cams'], tags: ['important'] });
  assert.equal(recordingOf(picked).record, 'selection');
  assert.deepEqual(patchRecording(picked, { record: 'all' }), node);
  // The fields the page does not show stay as they were.
  assert.equal(patchRecording({ ...node, zone: 'ams', roles: ['dvr'] }, { record: 'none' }).zone, 'ams');
});

test('exchange and fallback write only what differs from the default', () => {
  const off = patchRecording(node, { storageSync: false, fallback: 'redirect' });
  assert.deepEqual(off.dvr, { storage_sync: false, fallback: 'redirect' });
  assert.equal(recordingOf(off).storageSync, false);
  assert.equal(recordingOf(off).fallback, 'redirect');
  assert.deepEqual(patchRecording(off, { storageSync: true, fallback: 'inherit' }), node);
  assert.deepEqual(patchRecording(node, { fallback: 'off' }).dvr, { fallback: 'off' });
});

test('the input is never changed', () => {
  const entry: Obj = { ...node, dvr: { record: { ids: ['a'] } } };
  const before = JSON.stringify(entry);
  patchRecording(entry, { record: 'none', days: 3 });
  withRecording(entry, recordingOf(entry));
  assert.equal(JSON.stringify(entry), before);
});

test('a selection that names nothing blocks a save, one that names a channel does not', () => {
  assert.match(recordingProblem(patchRecording(node, { record: 'selection' })) ?? '', /at least one/);
  assert.equal(recordingProblem(patchRecording(node, { record: 'selection', selection: { ids: ['news1'], categories: [], tags: [] } })), null);
  assert.equal(recordingProblem(patchRecording(node, { record: 'none' })), null);
  assert.equal(recordingProblem(node), null);
});

test('what a policy records is counted among the channels that have a recording', () => {
  assert.deepEqual(recordedCount({ record: 'all', selection: { ids: [], categories: [], tags: [] } }, channels), { records: 3, of: 3 });
  assert.deepEqual(recordedCount({ record: 'none', selection: { ids: [], categories: [], tags: [] } }, channels), { records: 0, of: 3 });
  assert.deepEqual(recordedCount({ record: 'selection', selection: { ids: [], categories: [], tags: ['important'] } }, channels), { records: 2, of: 3 });
  // A selected channel without a recording is not counted: there is nothing to record.
  assert.deepEqual(recordedCount({ record: 'selection', selection: { ids: ['live-only', 'sport'], categories: [], tags: [] } }, channels), { records: 0, of: 3 });
});

test('the review names the channels that stop recording and the ceiling', () => {
  const saved = node;
  const draft = patchRecording(patchRecording(node, { record: 'selection', selection: { ids: [], categories: [], tags: ['important'] } }), { days: 5 });
  const notes = recordingNotes('n1', saved, draft, channels);
  assert.equal(notes.length, 2);
  assert.match(notes[0], /^1 channel stops recording on n1: cams\./);
  assert.match(notes[0], /the channel keeps running/);
  assert.match(notes[1], /at most 5 days/);
  assert.match(notes[1], /older is removed/);
});

test('the review also names the channels that start recording, and says nothing when nothing changes', () => {
  const none = patchRecording(node, { record: 'none' });
  const some = patchRecording(node, { record: 'selection', selection: { ids: ['news1', 'cams'], categories: [], tags: [] } });
  assert.match(recordingNotes('n1', none, some, channels)[0], /^2 channels start recording on n1: cams and news1\./);
  assert.match(recordingNotes('n1', some, none, channels)[0], /^2 channels stop recording on n1/);
  assert.deepEqual(recordingNotes('n1', node, node, channels), []);
  assert.deepEqual(recordingNotes('n1', node, patchRecording(node, { zone: 'x' } as never), channels), []);
  // A selection that keeps the same channels changes the policy but not what records.
  const wide = patchRecording(node, { record: 'selection', selection: { ids: [], categories: [], tags: ['important'] } });
  const wider = patchRecording(node, { record: 'selection', selection: { ids: [], categories: ['cams'], tags: ['important'] } });
  assert.match(recordingNotes('n1', wide, wider, channels)[0], /^1 channel starts recording on n1: cams/);
});

test('without the channels the review still says what happens', () => {
  assert.match(recordingNotes('n1', node, patchRecording(node, { record: 'none' }), null)[0], /stops recording every channel/);
  assert.match(recordingNotes('n1', node, patchRecording(node, { record: 'selection', selection: { ids: ['a'], categories: [], tags: ['hd'] } }), null)[0], /records only 1 id, 1 tag/);
  assert.match(recordingNotes('n1', patchRecording(node, { record: 'none' }), node, null)[0], /records every channel/);
});

test('exchange and the fallback have a sentence each, the fallback saying what the cluster does when it is followed', () => {
  const off = recordingNotes('n1', node, patchRecording(node, { storageSync: false }), channels);
  assert.match(off[0], /stops exchanging recordings with the other servers, in both directions/);
  assert.match(recordingNotes('n1', patchRecording(node, { storageSync: false }), node, channels)[0], /exchanges recordings with the other servers again/);
  assert.match(recordingNotes('n1', node, patchRecording(node, { fallback: 'redirect' }), channels)[0], /not on n1, it will send the viewer to the server that has it\./);
  assert.match(recordingNotes('n1', patchRecording(node, { fallback: 'off' }), node, channels, 'redirect')[0], /it will send the viewer to the server that has it \(like the cluster\)/);
  assert.match(recordingNotes('n1', node, patchRecording(node, { days: 2 }), channels)[0], /at most 2 days/);
  assert.match(recordingNotes('n1', patchRecording(node, { days: 2 }), node, channels)[0], /no longer cuts/);
});

test('the cluster fallback is read from the config; unwritten it is proxy', () => {
  assert.equal(clusterFallback({}), 'proxy');
  assert.equal(clusterFallback(null), 'proxy');
  assert.equal(clusterFallback({ cluster: { id: 'a' } }), 'proxy');
  assert.equal(clusterFallback({ cluster: { dvr_fallback: 'redirect' } }), 'redirect');
  assert.equal(clusterFallback({ cluster: { dvr_fallback: 'off' } }), 'off');
  const choices = fallbackChoices('proxy');
  assert.deepEqual(choices.map((c) => c.key), ['inherit', 'proxy', 'redirect', 'off']);
  assert.match(choices[0].hint, /fetch it through this server/);
  assert.match(fallbackChoices('off')[0].hint, /do nothing/);
});

test('words for a retention and for the space', () => {
  assert.equal(retentionWords(120), '5 days');
  assert.equal(retentionWords(24), '1 day');
  assert.equal(retentionWords(36), '1.5 days');
  assert.equal(retentionWords(1), '1 hour');
  assert.equal(retentionWords(12), '12 hours');
  assert.equal(spaceWords(12.34, 200), '12.3 of 200 GB used');
  assert.equal(spaceWords(12, null), '12 GB used');
  assert.equal(spaceWords(null, 200), '200 GB available');
  assert.equal(spaceWords(null, null), 'Not reported');
});

const DVR: ClusterDvr = {
  enabled: true,
  streams: [
    { stream: 'news1', nodes: [{ node: 'n1', mode: 'record', is_self: false, ranges: [{ from_ms: 5_000, to_ms: 9_000 }], seconds: 4, state: 'up' }, { node: 'n2', mode: 'mirror', is_self: true, ranges: [{ from_ms: 1_000, to_ms: 9_000 }], seconds: 8, state: 'up' }] },
    { stream: 'cams', nodes: [{ node: 'n1', mode: 'record', is_self: false, ranges: [{ from_ms: 3_000, to_ms: 9_000 }, { from_ms: 7_000, to_ms: 9_500 }], seconds: 6, state: 'up' }] },
    { stream: 'other', nodes: [{ node: 'n2', mode: 'record', is_self: true, ranges: [], seconds: 0, state: 'up' }] },
    { stream: 'copy', nodes: [{ node: 'n1', mode: 'repair', is_self: false, ranges: [{ from_ms: 4_000, to_ms: 5_000 }], seconds: 1, state: 'up' }] },
  ],
} as ClusterDvr;

test('what the cluster says a node holds: its channels, what it only copies, its oldest recording and its space', () => {
  const e = effectOf('n1', DVR, { usage: { dvr_gb: 12 }, capacity: { dvr_gb: 200 } });
  assert.deepEqual(e, { holds: 3, copies: 0, oldestMs: 3_000, usedGb: 12, capacityGb: 200 });
  assert.deepEqual(effectOf('n2', DVR, null), { holds: 2, copies: 1, oldestMs: 1_000, usedGb: null, capacityGb: null });
  assert.deepEqual(effectOf('nobody', DVR), { holds: 0, copies: 0, oldestMs: null, usedGb: null, capacityGb: null });
  assert.equal(effectOf('n1', null), null);
  assert.equal(effectOf('n1', { enabled: false, streams: [] }), null);
});

test('the oldest recording is said as how far back it goes', () => {
  const dur = (s: number) => `${Math.round(s)} s`;
  assert.equal(oldestWords(null, 10_000, dur), 'None yet');
  assert.equal(oldestWords(4_000, 10_000, dur), '6 s back');
  assert.equal(oldestWords(20_000, 10_000, dur), '0 s back');
});

test('a new neighbor starts as the Recording row says: All writes nothing, None the keyword, a selection its lists', () => {
  const empty = { ids: [], categories: [], tags: [] };
  assert.equal(startingPolicy('all', empty), undefined);
  assert.deepEqual(startingPolicy('none', empty), { record: 'none' });
  assert.deepEqual(startingPolicy('selection', { ids: ['a'], categories: [], tags: ['hd'] }), { record: { ids: ['a'], tags: ['hd'] } });
  assert.equal(startingPolicy('selection', empty), undefined);
});
