// Which streams may be picked as the input of another stream: never itself and never a stream that
// would close a loop, directly or through others. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { streamChoices, takenStreams, wouldLoop, type StreamLike } from '../src/lib/streamloop.ts';

const via = (id: string, ...from: string[]): StreamLike => ({ id, inputs: from.map((stream) => ({ type: 'stream', stream })) });
const file = (id: string): StreamLike => ({ id, inputs: [{ type: 'file' }] });

test('a stream cannot take itself', () => {
  assert.equal(wouldLoop({}, 'a', 'a'), true);
});

test('a stream that takes this one as input would make a loop, directly or through others', () => {
  const cfg = { b: via('b', 'a'), c: via('c', 'b'), d: file('d'), e: via('e', 'd') };
  assert.equal(wouldLoop(cfg, 'a', 'b'), true);
  assert.equal(wouldLoop(cfg, 'a', 'c'), true);
  assert.equal(wouldLoop(cfg, 'a', 'd'), false);
  assert.equal(wouldLoop(cfg, 'a', 'e'), false);
});

test('a loop between other streams does not hang the check', () => {
  const cfg = { x: via('x', 'y'), y: via('y', 'x') };
  assert.equal(wouldLoop(cfg, 'a', 'x'), false);
});

test('an input that is off, or of another type, does not count', () => {
  const off: StreamLike = { id: 'b', inputs: [{ type: 'stream', stream: 'a', enabled: false }] };
  assert.deepEqual(takenStreams(off), []);
  assert.equal(wouldLoop({ b: off }, 'a', 'b'), false);
  assert.deepEqual(takenStreams({ id: 'c', inputs: [{ type: 'gammity', stream: 'a' }] }), []);
  assert.deepEqual(takenStreams(undefined), []);
});

test('the choices leave out the stream itself, loops and parts of an inline transcode, and follow the search', () => {
  const rows = [
    { id: 'a', name: 'Alpha', status: 'onair', bitrate_bps: 1, video_codec: 'H.264' },
    { id: 'b', name: 'Beta', status: 'onair', bitrate_bps: 2 },
    { id: 'c', name: 'News One', status: 'off', bitrate_bps: 0 },
    { id: 'd', name: 'Delta', status: 'idle', bitrate_bps: 0 },
    { id: 'd.src', name: 'Delta source', status: 'onair', bitrate_bps: 3, part_of: 'd' },
  ];
  const cfg = { b: via('b', 'a'), c: file('c'), d: file('d') };
  const all = streamChoices(rows, cfg, 'a');
  assert.deepEqual(all.choices.map((c) => c.id), ['c', 'd']);
  assert.equal(all.looping, 1);
  assert.deepEqual(streamChoices(rows, cfg, 'a', 'NEWS').choices.map((c) => c.id), ['c']);
  assert.deepEqual(streamChoices(rows, cfg, 'a', 'd').choices.map((c) => c.id), ['d']);
});
