// The log view splits a message into text and `key=value` fields. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { moduleOf, splitMessage } from '../src/lib/logfields.ts';

test('trailing fields are split off the text', () => {
  const r = splitMessage('input connected stream=news bitrate=4200');
  assert.equal(r.text, 'input connected');
  assert.deepEqual(r.fields, [
    { key: 'stream', value: 'news' },
    { key: 'bitrate', value: '4200' },
  ]);
});

test('quoted values keep their spaces', () => {
  const r = splitMessage('probe failed error="connection refused" attempt=3');
  assert.equal(r.text, 'probe failed');
  assert.deepEqual(r.fields[0], { key: 'error', value: 'connection refused' });
});

test('a message without fields, or with an equals sign inside the text, stays whole', () => {
  assert.deepEqual(splitMessage('starting'), { text: 'starting', fields: [] });
  assert.deepEqual(splitMessage('a=b then more words'), { text: 'a=b then more words', fields: [] });
  assert.deepEqual(splitMessage('url http://x/?a=b ok'), { text: 'url http://x/?a=b ok', fields: [] });
});

test('the module is the crate part of the target', () => {
  assert.equal(moduleOf('gammity_input::udp::rx'), 'gammity_input');
  assert.equal(moduleOf('main'), 'main');
});
