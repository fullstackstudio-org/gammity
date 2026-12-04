// The transcoding policy of a cluster node on the node page: reading and writing the changes of a
// profile, what the node runs now. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  addChange,
  changesOf,
  changeWords,
  ladderLines,
  parsePositive,
  removeChange,
  sessionsWord,
  withRendition,
  withSetting,
} from '../src/lib/nodetranscoding.ts';

type Obj = Record<string, unknown>;

const node: Obj = { id: 'b', relation: 'neighbor', url: 'http://192.0.2.2:8443' };

test('a node without a policy changes nothing; adding a profile writes only its id', () => {
  assert.deepEqual(changesOf(node), []);
  const one = addChange(node, 'hd');
  assert.deepEqual(one.transcoding, { profiles: [{ id: 'hd' }] });
  assert.equal(addChange(one, 'hd'), one, 'a profile is changed once');
  const [c] = changesOf(one);
  assert.equal(c.id, 'hd');
  assert.equal(changeWords(c), 'Nothing changed yet');
  // Removing the last change removes the key: the entry is as it was.
  assert.deepEqual(removeChange(one, 'hd'), node);
});

test('hardware and a full GPU follow the profile again when cleared', () => {
  let e = addChange(node, 'hd');
  e = withSetting(e, 'hd', 'hw', 'none');
  e = withSetting(e, 'hd', 'on_full', 'cpu');
  assert.deepEqual(e.transcoding, { profiles: [{ id: 'hd', hw: 'none', on_full: 'cpu' }] });
  assert.equal(changeWords(changesOf(e)[0]), 'Software (CPU), encode the rest on the CPU');
  e = withSetting(e, 'hd', 'hw', null);
  assert.deepEqual(e.transcoding, { profiles: [{ id: 'hd', on_full: 'cpu' }] });
});

test('rendition fields are set per rendition and an empty override goes', () => {
  let e = addChange(node, 'hd');
  e = withRendition(e, 'hd', '1080p', 'bitrate_kbps', 3000);
  e = withRendition(e, 'hd', '1080p', 'height', 720);
  assert.deepEqual(e.transcoding, {
    profiles: [{ id: 'hd', rendition_overrides: [{ id: '1080p', video: { bitrate_kbps: 3000, height: 720 } }] }],
  });
  const c = changesOf(e)[0];
  assert.deepEqual(c.renditions['1080p'], { bitrate_kbps: 3000, height: 720 });
  assert.equal(changeWords(c), '1 rendition lighter');
  // Clearing a field that was never set adds nothing.
  assert.deepEqual(withRendition(e, 'hd', '720p', 'width', null), e);
  e = withRendition(e, 'hd', '1080p', 'bitrate_kbps', null);
  e = withRendition(e, 'hd', '1080p', 'height', null);
  assert.deepEqual(e.transcoding, { profiles: [{ id: 'hd' }] });
});

test('settings the page does not show are kept and counted', () => {
  const written: Obj = {
    ...node,
    transcoding: {
      profiles: [{ id: 'hd', rendition_overrides: [{ id: '1080p', video: { preset: 'p1', bitrate_kbps: 4000 }, audio: { bitrate_kbps: 96 } }] }],
    },
  };
  const c = changesOf(written)[0];
  assert.deepEqual(c.renditions['1080p'], { bitrate_kbps: 4000 });
  assert.equal(c.other, 2);
  const e = withRendition(written, 'hd', '1080p', 'bitrate_kbps', null);
  assert.deepEqual(e.transcoding, {
    profiles: [{ id: 'hd', rendition_overrides: [{ id: '1080p', video: { preset: 'p1' }, audio: { bitrate_kbps: 96 } }] }],
  });
  assert.equal(changeWords(changesOf(e)[0]), '2 more settings');
});

test('only positive whole numbers are taken', () => {
  assert.equal(parsePositive(' 2500 '), 2500);
  assert.equal(parsePositive(''), null);
  assert.equal(parsePositive('0'), null);
  assert.equal(parsePositive('2.5'), null);
  assert.equal(parsePositive('abc'), null);
});

test('the ladders of a node say where they run', () => {
  const lines = ladderLines([
    { id: 'ingest:tv', state: 'running' },
    { id: 'transcode:tv~transcode', state: 'running', cpu_cores: 1.25, gpu: [{ device: 'nvidia:0', decode_sessions: 1, encode_sessions: 2 }] },
    { id: 'transcode:ladder', state: 'running', cpu_cores: 3 },
    { id: 'transcode:bad', state: 'failed', reason: 'no encoder libx265', gpu_degraded: true },
  ]);
  assert.deepEqual(lines, [
    { id: 'bad', state: 'Failed: no encoder libx265', where: '–', degraded: true },
    { id: 'ladder', state: 'Running', where: '3 CPU cores', degraded: false },
    { id: 'tv', state: 'Running', where: 'nvidia:0: 1 decode, 2 encode; 1.3 CPU cores', degraded: false },
  ]);
  assert.deepEqual(ladderLines(undefined), []);
});

test('the sessions of all GPUs in one line', () => {
  assert.equal(sessionsWord([]), null);
  assert.equal(
    sessionsWord([
      { id: 'nvidia:0', sessions: 3, max_sessions: 16 },
      { id: 'nvidia:1', sessions: 1, max_sessions: 16 },
    ] as never),
    '4 of 32 sessions in use',
  );
  assert.equal(sessionsWord([{ id: 'renderD128', sessions: 1 }] as never), '1 session in use');
});
