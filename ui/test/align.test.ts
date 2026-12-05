// The words and the estimate of the alignment section on the stream page. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { lagText, liveLine, reasonText, secs, stateTone, stateWord, tightenTarget, tightenText } from '../src/lib/align.ts';

const member = (lag_ms: number, floor_ms = 3000, max_ms = 45000, present = true) => ({ present, lag_ms, floor_ms, max_ms });

test('seconds and lags read as the dashboard shows them', () => {
  assert.equal(secs(21000), '21.0 s');
  assert.equal(secs(null), '-');
  assert.equal(lagText(0), '0.0 s');
  assert.equal(lagText(12000), '+12.0 s');
});

test('tighten picks the smallest target inside the most intervals (the worked example of the plan)', () => {
  // min 3, max 45; lags 0, 12, 30: intervals [3,45] [15,57] [33,75] -> 33.
  assert.equal(tightenTarget([member(0), member(12000), member(30000)]), 33000);
  // A member that is absent does not count.
  assert.equal(tightenTarget([member(0), member(12000), member(30000, 3000, 45000, false)]), 15000);
  assert.equal(tightenTarget([]), null);
});

test('the confirmation names the skip, or says nothing is skipped', () => {
  const members = [member(0), member(12000), member(30000, 3000, 45000, false)];
  const t = tightenText(33000, members);
  assert.equal(t.skipMs, 18000);
  assert.match(t.detail, /from 33\.0 s to about 15\.0 s/);
  assert.match(t.detail, /skips about 18\.0 s/);
  assert.match(tightenText(15000, members).detail, /nothing is skipped/);
});

test('the live line and the reasons are plain words', () => {
  assert.match(liveLine({ state: 'aligned', delay_ms: 21000, error_ms: -40 }), /holds 21\.0 s .* within 40 ms/);
  assert.match(liveLine({ state: 'converging', delay_ms: 20000, target_delay_ms: 21000 }), /1\.0 s to go/);
  assert.match(reasonText('too_far_behind', 4000), /too late by 4\.0 s/);
  assert.equal(reasonText(null), '');
});

test('a stream without memory for its buffer says so', () => {
  assert.equal(stateWord('no_memory'), 'No memory');
  assert.equal(stateTone('no_memory'), 'bad');
  assert.match(liveLine({ state: 'no_memory' } as Parameters<typeof liveLine>[0]), /shortest delay/);
});
