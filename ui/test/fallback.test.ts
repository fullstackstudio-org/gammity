// The fallback of a stream as a config value and in words. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { applyStreamMode, describeInfo, describeValue, fallbackMode, fromInput, ownFallbackKind, streamFallbackMode, toInput, withMode } from '../src/lib/fallback.ts';

test('the mode follows the shape of the value', () => {
  assert.equal(fallbackMode(undefined), 'unset');
  assert.equal(fallbackMode(null), 'unset');
  assert.equal(fallbackMode('none'), 'none');
  assert.equal(fallbackMode({ image: { path: '/m/a.png' } }), 'picture');
  assert.equal(fallbackMode({ file: { path: '/m/a.ts' } }), 'video');
  assert.equal(fallbackMode({ stream: 'news' }), 'stream');
  assert.equal(fallbackMode({ gammity: { from: ['hq'], stream: 'news' } }), 'stream');
});

test('switching the mode keeps the value when the mode stays', () => {
  const pic = { image: { path: '/m/a.png', text: 'No signal' } };
  assert.equal(withMode(pic, 'picture'), pic);
  assert.deepEqual(withMode(pic, 'video'), { file: { path: '' } });
  assert.equal(withMode(pic, 'unset'), undefined);
  assert.equal(withMode(pic, 'none'), 'none');
});

test('a picked stream input becomes a stream or gammity fallback and back', () => {
  assert.deepEqual(fromInput({ type: 'stream', id: 'stream-news', stream: 'news' }), { stream: 'news' });
  assert.deepEqual(fromInput({ type: 'gammity', id: 'g', from: ['node-b'], stream: 'news', transport: 'auto' }), {
    gammity: { from: ['node-b'], stream: 'news' },
  });
  assert.equal(fromInput({ type: 'udp', id: 'u' }), undefined);
  assert.deepEqual(toInput({ stream: 'news' }), { type: 'stream', id: 'fallback', stream: 'news' });
  assert.deepEqual(toInput({ gammity: { from: ['hq'], stream: 'x' } }), { type: 'gammity', id: 'fallback', from: ['hq'], stream: 'x' });
  assert.equal(toInput({ image: { path: '/a.png' } }), null);
});

test('values and status lines in words', () => {
  assert.equal(describeValue({ image: { path: '/var/lib/gammity/media/slate.png' } }), 'picture slate.png');
  assert.equal(describeValue({ stream: 'news' }, (id) => `News (${id})`), 'stream News (news)');
  assert.equal(describeValue({ gammity: { from: ['hq'], stream: 'news' } }), 'stream news on hq');
  assert.equal(describeInfo({ origin: 'global', kind: 'image', target: '/m/slate.png' }), 'Global fallback: picture slate.png');
  assert.equal(describeInfo({ origin: 'own', kind: 'file', target: '/m/loop.ts' }), 'Own fallback: video loop.ts (the last input)');
  assert.equal(describeInfo({ origin: 'stream', kind: 'gammity', target: 'hq,east/news' }), 'Fallback of this stream: stream news on hq,east');
  assert.equal(describeInfo({ origin: 'none' }), 'No fallback');
  assert.equal(describeInfo(undefined), 'No fallback');
});

const udp = { id: 'a', type: 'udp' };
const pic = { id: 'fb', type: 'image', path: '/m/a.png' };
const clip = { id: 'fb', type: 'file', path: '/m/a.ts', loop: true };

test('the stream control derives one mode from the own input and backup.fallback', () => {
  assert.equal(streamFallbackMode([udp], undefined), 'default');
  assert.equal(streamFallbackMode([udp], 'none'), 'none');
  assert.equal(streamFallbackMode([udp], { stream: 'news' }), 'stream');
  assert.equal(streamFallbackMode([udp], { gammity: { from: ['hq'], stream: 'news' } }), 'stream');
  assert.equal(streamFallbackMode([udp, pic], undefined), 'picture');
  assert.equal(streamFallbackMode([udp, clip], undefined), 'video');
  // An own input wins over backup.fallback; a lone looping file is the primary input, not a fallback.
  assert.equal(streamFallbackMode([udp, pic], 'none'), 'picture');
  assert.equal(streamFallbackMode([clip], undefined), 'default');
  assert.equal(ownFallbackKind([udp, { id: 'f', type: 'file', path: 'x', loop: false }]), null);
});

test('changing the mode cleans up the other side', () => {
  // default -> picture: own input appended, nothing in backup.fallback
  let r = applyStreamMode([udp], undefined, 'picture', 'fallback');
  assert.deepEqual(r.inputs, [udp, { id: 'fallback', type: 'image', path: '' }]);
  assert.equal(r.fallback, undefined);
  // picture -> video keeps the input id
  r = applyStreamMode([udp, pic], undefined, 'video');
  assert.deepEqual(r.inputs, [udp, { id: 'fb', type: 'file', path: '', loop: true }]);
  // picture -> none removes the own input and sets "none"
  r = applyStreamMode([udp, pic], undefined, 'none');
  assert.deepEqual(r.inputs, [udp]);
  assert.equal(r.fallback, 'none');
  // none -> picture clears backup.fallback
  r = applyStreamMode([udp], 'none', 'picture');
  assert.equal(r.fallback, undefined);
  assert.equal(r.inputs.length, 2);
  // video -> stream: input removed, an empty stream awaits the picker
  r = applyStreamMode([udp, clip], undefined, 'stream');
  assert.deepEqual(r.inputs, [udp]);
  assert.deepEqual(r.fallback, { stream: '' });
  // stream -> default unsets; same mode changes nothing
  r = applyStreamMode([udp], { stream: 'news' }, 'default');
  assert.equal(r.fallback, undefined);
  const same = [udp];
  const keep = { stream: 'news' };
  r = applyStreamMode(same, keep, 'stream');
  assert.equal(r.inputs, same);
  assert.equal(r.fallback, keep);
});
