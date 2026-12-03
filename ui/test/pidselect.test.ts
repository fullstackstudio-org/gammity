// The logic of the PID selector builder. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { SelectablePid } from '../src/lib/api-types.ts';
import { buildSelector, codecsOf, emptyParts, languagesOf, matchCount, parseSelector, streamLine } from '../src/lib/pidselect.ts';

const s = (pid: number, kind: string, codec: string | null, language: string | null, position: number): SelectablePid =>
  ({ bitrate_bps: 0, pid, kind, codec, language, matched: false, position, selector: '', stream_type: 0 }) as SelectablePid;
const streams = [s(211, 'video', 'h264', null, 0), s(221, 'audio', 'mp2', 'deu', 0), s(222, 'audio', 'aac', 'nld', 1), s(223, 'audio', 'aac', 'DEU', 2)];

test('builds the selector text from the chosen parts', () => {
  assert.equal(buildSelector(emptyParts()), '');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'video' }), 'video');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'audio', codec: 'aac', language: 'nld', position: '0' }), 'audio:aac:nld#0');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'audio', language: 'deu' }), 'audio:deu');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'pmt', codec: 'aac' }), 'pmt');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'pid', pid: '221' }), '221');
  assert.equal(buildSelector({ ...emptyParts(), kind: 'pid', pid: 'x' }), '');
});

test('codecs and languages are the ones present live for the kind', () => {
  assert.deepEqual(codecsOf(streams, 'audio'), ['mp2', 'aac']);
  assert.deepEqual(codecsOf(streams, 'teletext'), []);
  assert.deepEqual(languagesOf(streams, 'audio'), ['deu', 'nld']);
  assert.deepEqual(languagesOf(streams, 'audio', 'aac'), ['nld', 'deu']);
});

test('the position is only worth offering when more than one stream matches', () => {
  assert.equal(matchCount(streams, { ...emptyParts(), kind: 'video' }), 1);
  assert.equal(matchCount(streams, { ...emptyParts(), kind: 'audio' }), 3);
  assert.equal(matchCount(streams, { ...emptyParts(), kind: 'audio', language: 'deu' }), 2);
});

test('quick pick line', () => {
  assert.equal(streamLine(streams[1]), '221 — audio mp2 deu');
  assert.equal(streamLine(streams[0]), '211 — video h264');
});

test('typed text reads back into parts', () => {
  assert.deepEqual(parseSelector('audio:aac:nld#1'), { ...emptyParts(), kind: 'audio', codec: 'aac', language: 'nld', position: '1' });
  assert.deepEqual(parseSelector('Audio:DEU'), { ...emptyParts(), kind: 'audio', language: 'deu' });
  assert.equal(parseSelector('pcr')?.kind, 'pcr');
  assert.equal(parseSelector('221')?.pid, '221');
  assert.equal(parseSelector('codec:h264'), null);
});

import { altText, joinAlts, parseAlts } from '../src/lib/pidselect.ts';

test('fallbacks: text with | reads into rows and back', () => {
  const rows = parseAlts('audio:aac:nld | audio:nld | codec:h264');
  assert.equal(rows.length, 3);
  assert.equal(altText(rows[1]), 'audio:nld');
  assert.equal(rows[2].raw, 'codec:h264');
  assert.equal(joinAlts(rows), 'audio:aac:nld | audio:nld | codec:h264');
  assert.equal(parseAlts('').length, 1);
  assert.equal(joinAlts(parseAlts('')), '');
});
