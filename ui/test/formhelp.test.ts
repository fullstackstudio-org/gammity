// Unit test of the help-line and unit helpers of the settings forms (src/lib/form/labels.ts).
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { FIELD_LABELS, splitHelp, unitOf } from '../src/lib/form/labels.ts';

test('splitHelp keeps a short help whole and moves the rest behind More', () => {
  assert.deepEqual(splitHelp('Serve the playlist.'), { first: 'Serve the playlist.', rest: '' });
  assert.deepEqual(splitHelp('First sentence. Second sentence here.'), { first: 'First sentence.', rest: 'Second sentence here.' });
});

test('splitHelp cuts a long first sentence at a word and keeps all of it', () => {
  const long = `${'word '.repeat(40).trim()}. Tail.`;
  const { first, rest } = splitHelp(long);
  assert.ok(first.endsWith('…'));
  assert.ok(first.length <= 125);
  assert.equal(`${first.slice(0, -1)} ${rest}`.replace(/\s+/g, ' '), long.replace(/\s+/g, ' '));
});

test('microseconds and megabits have units; the network tuning words are plain', () => {
  assert.equal(unitOf('busy_poll_us'), 'µs');
  assert.equal(unitOf('sync_mbps'), 'Mbit/s');
  assert.equal(FIELD_LABELS['settings.net.busy_poll_us'], 'Busy polling');
  assert.equal(FIELD_LABELS['settings.udp_flush_ms'], 'UDP send interval');
});
