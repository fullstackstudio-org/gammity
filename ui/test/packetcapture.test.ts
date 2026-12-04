// The words and numbers of the packet capture dialog and list. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { PacketCapture } from '../src/lib/api-types.ts';
import { contentWord, durationWord, formatHelp, ofStream, progress, startBody, stateWord, whatWord } from '../src/lib/packetcapture.ts';

const capture = (over: Partial<PacketCapture> = {}): PacketCapture => ({
  id: 'news-input-udp-1',
  stream: 'news',
  side: 'input',
  target: 'udp',
  format: 'pcap',
  state: 'running',
  content: null,
  file_name: 'news-input-udp-1.pcap',
  started_ms: 1_000,
  finished_ms: null,
  seconds: 30,
  max_bytes: 134_217_728,
  size_bytes: 0,
  records: 0,
  dropped: 0,
  ended_by: null,
  error: null,
  by: null,
  ...over,
});

test('lengths are said in seconds and minutes', () => {
  assert.equal(durationWord(30), '30 s');
  assert.equal(durationWord(60), '1 min');
  assert.equal(durationWord(600), '10 min');
  assert.equal(durationWord(90), '90 s');
});

test('a capture says where it came from and how it ended', () => {
  assert.equal(whatWord(capture()), 'Input udp');
  assert.equal(whatWord(capture({ side: 'output', target: 'srt' })), 'Output srt');
  assert.equal(stateWord(capture()), 'Recording');
  assert.equal(stateWord(capture({ state: 'done', ended_by: 'size' })), 'Done (size limit)');
  assert.equal(stateWord(capture({ state: 'done', ended_by: 'time' })), 'Done');
  assert.equal(stateWord(capture({ state: 'failed' })), 'Failed');
});

test('the content line follows what was written', () => {
  assert.match(contentWord(capture({ content: 'udp' })), /real UDP datagrams/);
  assert.match(contentWord(capture({ content: 'ts_in_udp' })), /synthetic/);
  assert.match(contentWord(capture({ content: 'ts', format: 'ts' })), /bytes only/);
  assert.match(contentWord(capture()), /Nothing/);
  assert.match(formatHelp('pcap', 'udp'), /real UDP datagrams/);
  assert.match(formatHelp('pcap', 'srt'), /synthetic UDP/);
  assert.match(formatHelp('ts', 'srt'), /plain transport stream/);
});

test('progress runs from the start to the length and is full when over', () => {
  assert.equal(progress(capture(), 1_000), 0);
  assert.equal(progress(capture(), 16_000), 0.5);
  assert.equal(progress(capture(), 99_000), 1);
  assert.equal(progress(capture({ state: 'done' }), 5_000), 1);
});

test('the request leaves the default length out', () => {
  assert.deepEqual(startBody('news', 'input', 'udp', 'pcap', 30), { stream: 'news', side: 'input', target: 'udp', format: 'pcap' });
  assert.deepEqual(startBody('news', 'output', 'srt', 'ts', 120), { stream: 'news', side: 'output', target: 'srt', format: 'ts', seconds: 120 });
});

test('the captures of a stream and a side', () => {
  const list = [capture(), capture({ id: 'b', side: 'output' }), capture({ id: 'c', stream: 'other' })];
  assert.deepEqual(ofStream(list, 'news').map((c) => c.id), ['news-input-udp-1', 'b']);
  assert.deepEqual(ofStream(list, 'news', 'output').map((c) => c.id), ['b']);
});
