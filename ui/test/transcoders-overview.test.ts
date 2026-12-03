// The logic of the Transcoders page for both models (task 13.13b.7): the filters of the list, what
// the "Transcode streams" helper writes and offers, and how a conversion is reviewed. Run with
// `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  MODEL_TEXT,
  NO_FILTER,
  SEPARATE_CREATES,
  addTranscode,
  afterConvert,
  candidateStreams,
  canContinue,
  convertBody,
  convertPath,
  deviceChoices,
  filterRows,
  filtersSet,
  hardBlockers,
  inlineSection,
  inlineSummary,
  modelLabel,
  modelOf,
  rememberConfirmable,
  rowName,
  separateOffered,
} from '../src/lib/transcode/overview.ts';
import type { Conversion } from '../src/lib/transcode/types.ts';

type Obj = Record<string, any>;

const rows = [
  { id: 'news~transcode', kind: 'inline' as const, stream: 'news', state: 'running', device: 'nvidia:0' },
  { id: 'sport~transcode', kind: 'inline' as const, stream: 'sport', state: 'idle' },
  { id: 'old', kind: 'standalone' as const, state: 'running', device: 'nvidia:1', split_device: 'nvidia:0' },
  { id: 'older', kind: 'standalone' as const, state: 'failed' },
  { id: 'legacy', state: 'idle' },
];

test('a worker belongs to the first model only when it is the transcoder of a stream', () => {
  assert.equal(modelOf(rows[0]), 'stream');
  assert.equal(modelOf(rows[2]), 'separate');
  assert.equal(modelOf(rows[4]), 'separate', 'an older server sends no kind');
  assert.equal(modelLabel('stream'), 'In the stream itself');
  assert.equal(modelLabel('separate'), 'Separate streams');
});

test('a row is named after the stream for the first model and the transcoder for the second', () => {
  assert.equal(rowName(rows[0]), 'news');
  assert.equal(rowName(rows[2]), 'old');
});

test('the filters narrow the list by kind, state and GPU', () => {
  assert.equal(filterRows(rows, NO_FILTER).length, 5);
  assert.deepEqual(filterRows(rows, { ...NO_FILTER, kind: 'stream' }).map((r) => r.id), ['news~transcode', 'sport~transcode']);
  assert.deepEqual(filterRows(rows, { ...NO_FILTER, kind: 'separate' }).map((r) => r.id), ['old', 'older', 'legacy']);
  assert.deepEqual(filterRows(rows, { ...NO_FILTER, state: 'running' }).map((r) => r.id), ['news~transcode', 'old']);
  assert.deepEqual(filterRows(rows, { ...NO_FILTER, gpu: 'nvidia:0' }).map((r) => r.id), ['news~transcode', 'old'], 'a split pipeline counts for both devices');
  assert.deepEqual(filterRows(rows, { ...NO_FILTER, gpu: 'none' }).map((r) => r.id), ['sport~transcode', 'older', 'legacy']);
  assert.deepEqual(filterRows(rows, { kind: 'separate', state: 'running', gpu: 'nvidia:1' }).map((r) => r.id), ['old']);
  assert.equal(filtersSet(NO_FILTER), 0);
  assert.equal(filtersSet({ kind: 'stream', state: '', gpu: 'none' }), 2);
});

test('the GPU filter offers the known GPUs and the devices in use, once and sorted', () => {
  assert.deepEqual(deviceChoices(rows, ['nvidia:2']), ['nvidia:0', 'nvidia:1', 'nvidia:2']);
  assert.deepEqual(deviceChoices([]), []);
});

test('the separate-streams model is offered only where the server says so', () => {
  assert.equal(separateOffered(null), false, 'nothing known yet: the default model alone');
  assert.equal(separateOffered({ separate_streams: { offered: false } }), false);
  assert.equal(separateOffered({ separate_streams: { offered: true } }), true);
  assert.equal(separateOffered({}), true, 'a server that does not know the field has always offered it');
});

test('the words of the two models name what each does', () => {
  assert.equal(MODEL_TEXT.stream.label, 'Transcode the stream itself');
  assert.equal(MODEL_TEXT.separate.label, 'Create separate rendition streams');
  assert.match(MODEL_TEXT.separate.text, /This creates new streams \(one per rendition\), separate from the source stream\./);
  assert.equal(SEPARATE_CREATES, 'This creates new streams (one per rendition), separate from the source stream.');
});

test('the helper offers streams but not the rendition streams of the other model', () => {
  const streams: Obj[] = [
    { id: 'news', name: 'News' },
    { id: 'sport', transcode: { renditions: [{ id: 'hd' }] } },
    { id: 'off', transcode: { enabled: false, renditions: [{ id: 'hd' }] } },
    { id: 'news_hd', inputs: [{ type: 'transcode', transcoder: 'news', rendition: 'hd' }] },
  ];
  assert.deepEqual(candidateStreams(streams), [
    { id: 'news', name: 'News', reason: null },
    { id: 'sport', name: '', reason: 'Already transcoded' },
    { id: 'off', name: '', reason: 'Already transcoded' },
  ]);
  assert.deepEqual(candidateStreams(streams, 'new').map((c) => c.id), ['news']);
});

test('the helper writes the stream transcode section by default: one rendition or the ladder', () => {
  const single = inlineSection({ preset: 'single' });
  assert.equal(single.renditions.length, 1);
  assert.equal(single.hw, undefined, 'auto is the default and stays out of the config');
  const ladder = inlineSection({ preset: 'ladder', rungs: ['720p', '360p'], hw: 'nvenc' });
  assert.deepEqual(ladder.renditions.map((r: Obj) => r.id), ['720p', '360p']);
  assert.equal(ladder.hw, 'nvenc');
  // A profile supplies the renditions: "Apply profile to streams" writes `transcode.profile`.
  assert.deepEqual(inlineSection({ preset: 'ladder', profile: 'hd-ladder' }), { profile: 'hd-ladder' });
  assert.deepEqual(inlineSection({ preset: 'ladder', profile: 'hd-ladder', hw: 'qsv' }), { profile: 'hd-ladder', hw: 'qsv' });
});

test('HEVC lowers the bit rate and drops the H.264 profile on every rendition', () => {
  const t = inlineSection({ preset: 'ladder', rungs: ['1080p'], codec: 'hevc' });
  const v = t.renditions[0].video;
  assert.equal(v.codec, 'hevc');
  assert.equal(v.profile, undefined);
  assert.equal(v.bitrate_kbps, 3000);
  assert.equal(v.max_bitrate_kbps, 4500);
});

test('the section goes on the picked streams only and never on one that is already transcoded', () => {
  const list: Obj[] = [{ id: 'a' }, { id: 'b', transcode: { renditions: [] } }, { id: 'c', inputs: [{ type: 'transcode' }] }, { id: 'd' }];
  let made = 0;
  const done = addTranscode(list, ['a', 'b', 'c', 'd', 'missing'], () => ({ n: ++made }));
  assert.deepEqual(done, ['a', 'd']);
  assert.deepEqual(list[0].transcode, { n: 1 });
  assert.deepEqual(list[3].transcode, { n: 2 }, 'every stream gets a section of its own');
  assert.deepEqual(list[1].transcode, { renditions: [] });
  assert.equal(list[2].transcode, undefined);
});

test('the preview names the renditions or the profile', () => {
  assert.equal(inlineSummary(inlineSection({ preset: 'ladder', rungs: ['720p', '360p'] }), []), '2 renditions (720p, 360p)');
  assert.equal(inlineSummary(inlineSection({ preset: 'single' }), []), '1 rendition (h264)');
  const profiles = [{ id: 'p', renditions: [{ id: 'hd' }, { id: 'sd' }] }];
  assert.equal(inlineSummary({ profile: 'p' }, profiles), 'profile p (hd, sd)');
});

test('each conversion goes to its own route', () => {
  assert.equal(convertPath('inline', 'tv1'), '/transcoders/tv1/convert/inline');
  assert.equal(convertPath('standalone', 'tv1'), '/streams/tv1/transcode/convert/standalone');
  assert.equal(convertPath('inline', 'a b'), '/transcoders/a%20b/convert/inline');
  assert.deepEqual(convertBody([]), { confirm: [] }, 'an empty body confirms nothing');
  assert.deepEqual(convertBody(['rendition_dvr']), { confirm: ['rendition_dvr'] });
});

const conversion = (extra: Partial<Conversion> = {}): Conversion => ({
  kind: 'inline',
  stream: 'tv1',
  transcoder: 'tv1',
  applicable: true,
  config: {},
  changes: [],
  blockers: [],
  notes: [],
  ...extra,
});

test('a conversion goes on to the config diff only when nothing blocks it', () => {
  assert.equal(canContinue(null), false);
  assert.equal(canContinue(conversion()), true);
  const dvr = { code: 'rendition_dvr', path: 'streams[1].dvr', message: 'The archive would no longer be served.', confirmable: true };
  const hard = { code: 'rendition_stream_settings', path: 'streams[1]', message: 'Has processing of its own.', confirmable: false };
  assert.equal(canContinue(conversion({ applicable: false, blockers: [dvr] })), false, 'a confirmable blocker blocks until it is confirmed');
  assert.equal(canContinue(conversion({ applicable: false, blockers: [dvr, hard] })), false);
  assert.deepEqual(hardBlockers(conversion({ applicable: false, blockers: [dvr, hard] })), [hard]);
  // Even when a client is told the proposal is applicable, a blocker in the list stops it.
  assert.equal(canContinue(conversion({ applicable: true, blockers: [hard] })), false);
});

test('a confirmable blocker keeps its checkbox after it is confirmed', () => {
  const dvr = { code: 'rendition_dvr', path: 'p', message: 'm', confirmable: true };
  const hard = { code: 'ladder_subset', path: 'p', message: 'm', confirmable: false };
  let seen = rememberConfirmable([], [dvr, hard]);
  assert.deepEqual(seen, [dvr], 'a hard blocker never gets a checkbox');
  // Confirmed: the server no longer lists it, the checkbox stays.
  seen = rememberConfirmable(seen, []);
  assert.deepEqual(seen, [dvr]);
  seen = rememberConfirmable(seen, [dvr]);
  assert.equal(seen.length, 1, 'once');
});

test('after a saved conversion the person lands on the stream or on the new transcoder', () => {
  assert.deepEqual(afterConvert(conversion({ kind: 'inline', stream: 'tv1' })), { kind: 'stream', id: 'tv1' });
  assert.deepEqual(afterConvert(conversion({ kind: 'standalone', transcoder: 'tv1' })), { kind: 'transcoder', id: 'tv1' });
});

import { buildRows, searchMatches, stateGroup } from '../src/lib/transcode/overview.ts';

test('stateGroup folds the states into the four counts of the summary strip', () => {
  assert.equal(stateGroup('running'), 'running');
  for (const s of ['starting', 'queued', 'backoff']) assert.equal(stateGroup(s), 'starting');
  for (const s of ['failed', 'unavailable', 'waiting_for_device']) assert.equal(stateGroup(s), 'failed');
  for (const s of ['idle', 'disabled', 'unsaved']) assert.equal(stateGroup(s), 'idle');
});

test('searchMatches finds a worker by id, stream, source, device, decoder or rendition', () => {
  const r = { id: 'news~transcode', kind: 'inline' as const, stream: 'news', state: 'running', source: 'news~source', device: 'nvidia:0', decoder: 'h264_cuvid', renditions: [{ id: 'hd', encoder: 'h264_nvenc' }] };
  for (const q of ['', 'news', 'nvidia:0', 'cuvid', 'hd nvenc', 'NEWS source']) assert.ok(searchMatches(r, q), q);
  assert.ok(!searchMatches(r, 'sport'));
});

test('buildRows lists the workers, then the unsaved entries that have no status yet', () => {
  const rows = buildRows([], [{ id: 'new', source: 'a' }]);
  assert.deepEqual(rows.map((x) => [x.id, x.state, x.source]), [['new', 'unsaved', 'a']]);
});
