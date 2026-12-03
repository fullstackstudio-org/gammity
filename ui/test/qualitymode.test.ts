// The default-aware mode selection of quality monitoring. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { effectiveMode, modeToStore } from '../src/lib/qualitymode.ts';

test('an empty value shows the default', () => {
  assert.equal(effectiveMode(undefined, 'keyframes'), 'keyframes');
  assert.equal(effectiveMode(null, 'loudness'), 'loudness');
  assert.equal(effectiveMode('', 'loudness'), 'loudness');
});

test('an own value wins over the default', () => {
  assert.equal(effectiveMode('full', 'keyframes'), 'full');
});

test('picking the default stores nothing', () => {
  assert.equal(modeToStore('keyframes', 'keyframes'), undefined);
  assert.equal(modeToStore('full', 'keyframes'), 'full');
  assert.equal(modeToStore('off', 'keyframes'), 'off');
});
