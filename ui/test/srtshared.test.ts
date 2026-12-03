// The shared SRT port: its default port, the name an output answers to and the caller address.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { SHARED_SRT_PORT, onSharedPort, sharedCallerUrl, sharedSrtPort, srtRouteName } from '../src/lib/srtshared.ts';

test('the shared port defaults to 8891', () => {
  assert.equal(SHARED_SRT_PORT, 8891);
  assert.equal(sharedSrtPort({}), 8891);
  assert.equal(sharedSrtPort(null), 8891);
  assert.equal(sharedSrtPort({ srt: { port: 9500 } }), 9500);
});

test('only listeners with shared are on the shared port', () => {
  assert.ok(onSharedPort({ mode: 'listener', shared: true }));
  assert.ok(!onSharedPort({ mode: 'listener', port: 9101 }));
  assert.ok(!onSharedPort({ mode: 'caller', shared: true }));
});

test('callers ask for the streamid, else the stream id', () => {
  assert.equal(srtRouteName('npo1', { shared: true }), 'npo1');
  assert.equal(srtRouteName('npo1', { shared: true, streamid: 'news' }), 'news');
  assert.equal(srtRouteName('npo1', { shared: true, streamid: '  ' }), 'npo1');
});

test('the caller address names the stream in the stream id', () => {
  assert.equal(sharedCallerUrl('tv.example', 8891, 'npo1'), 'srt://tv.example:8891?streamid=#!::r=npo1');
  assert.equal(sharedCallerUrl('::1', 8891, 'a'), 'srt://[::1]:8891?streamid=#!::r=a');
});
