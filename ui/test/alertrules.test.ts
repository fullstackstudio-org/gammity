import { test } from 'node:test';
import assert from 'node:assert/strict';
import { TEMPLATES, METRICS, clean, describeRule, describeScope, newRuleId, problems, ruleFrom, span, type Rule } from '../src/lib/alertrules.ts';

test('a rule reads as a sentence', () => {
  assert.equal(describeRule({ id: 'a', metric: 'input_bitrate_kbps', op: 'below', threshold: 1500, for_s: 30 }), 'Input bit rate below 1500 kbit/s for 30 s');
  assert.equal(describeRule({ id: 'a', metric: 'cc_errors_per_min', op: 'above', threshold: 10 }), 'Continuity errors above 10 per minute for 1 min');
  assert.equal(describeRule({ id: 'a', metric: 'on_backup_input', for_s: 300 }), 'On a backup input for 5 min');
  assert.equal(describeRule({ id: 'a', metric: 'viewers', op: 'below', threshold: 1, for_s: 0 }), 'Viewers below 1');
  assert.equal(describeRule({ id: 'a', metric: 'transcoder_speed', threshold: 0.85, for_s: 60 }), 'Transcoder speed below 0.85 x real time for 1 min');
});

test('the scope is in words', () => {
  assert.equal(describeScope({ id: 'a', metric: 'viewers' }), 'Every stream');
  assert.equal(describeScope({ id: 'a', metric: 'viewers', streams: ['news', 'sport'] }), 'news, sport');
  assert.equal(describeScope({ id: 'a', metric: 'viewers', streams: ['a', 'b', 'c'], tags: ['hd'] }), '3 streams, tagged hd');
  assert.equal(describeScope({ id: 'a', metric: 'adapter_no_lock' }), 'Every adapter');
  assert.equal(describeScope({ id: 'a', metric: 'disk_free_percent' }), 'The server');
});

test('every template is a valid rule of a known metric', () => {
  const keys = METRICS.map((m) => m.key);
  const taken: string[] = [];
  for (const t of TEMPLATES) {
    assert.ok(keys.includes(t.rule.metric), t.value);
    const rule = ruleFrom(t, taken);
    taken.push(rule.id);
    assert.deepEqual(problems(rule, taken.slice(0, -1)), [], t.value);
  }
});

test('ids are numbered when taken', () => {
  assert.equal(newRuleId('Low bit rate!', []), 'low-bit-rate');
  assert.equal(newRuleId('x', ['x']), 'x-2');
  assert.equal(newRuleId('x', ['x', 'x-2']), 'x-3');
});

test('clean leaves defaults out and drops what the metric does not use', () => {
  const r: Rule = { id: 'a', metric: 'on_backup_input', op: 'above', threshold: 5, for_s: 60, clear_s: 15, severity: 'warning', streams: [], tags: [], notify_resolved: true, repeat_s: 0 };
  assert.deepEqual(clean(r), { id: 'a', metric: 'on_backup_input' });
  const n: Rule = { id: 'b', metric: 'input_bitrate_kbps', op: 'below', threshold: 1000, for_s: 30, severity: 'critical', streams: ['news'], exporters: ['chat'], notify_resolved: false };
  assert.deepEqual(clean(n), { id: 'b', metric: 'input_bitrate_kbps', threshold: 1000, for_s: 30, severity: 'critical', streams: ['news'], exporters: ['chat'], notify_resolved: false });
  // A rule about the server has no streams.
  assert.deepEqual(clean({ id: 'd', metric: 'disk_free_percent', threshold: 10, streams: ['x'] }), { id: 'd', metric: 'disk_free_percent', threshold: 10 });
});

test('problems are told in words', () => {
  assert.equal(problems({ id: 'Bad Id', metric: 'viewers', threshold: 1 }, []).length, 1);
  assert.equal(problems({ id: 'a', metric: 'viewers', threshold: 1 }, ['a'])[0], 'Another rule has this id.');
  assert.equal(problems({ id: 'a', metric: 'viewers' }, []).length, 1);
  assert.equal(problems({ id: 'a', metric: 'disk_free_percent', threshold: 120 }, []).length, 1);
  assert.equal(problems({ id: 'a', metric: 'scrambled' }, []).length, 0);
  assert.equal(problems({ id: 'a', metric: 'scrambled', repeat_s: 10 }, []).length, 1);
});

test('spans', () => {
  assert.equal(span(0), 'at once');
  assert.equal(span(90), '90 s');
  assert.equal(span(120), '2 min');
  assert.equal(span(7200), '2 h');
});
