// Unit test of the hook words and lookups: `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  BALANCER_REASON,
  askedWhy,
  droppedReasons,
  droppedTotal,
  externalLine,
  externalNote,
  hookIds,
  hookUses,
  leftWord,
  outputHookId,
  outputHookLine,
  resolveReason,
  resolveWord,
  selectWords,
  stateMark,
  stateWord,
  unusedText,
} from '../src/lib/hookview.ts';
import { guideSentence, sourceKind } from '../src/lib/epgsettings.ts';

test('the state of a hook is a word, and a disabled hook says so', () => {
  assert.equal(stateWord({ state: 'ok', enabled: true }), 'Working');
  assert.equal(stateWord({ state: 'failing', enabled: true }), 'Failing');
  assert.equal(stateWord({ state: 'open', enabled: true }), 'Paused after errors');
  assert.equal(stateWord({ state: 'idle', enabled: true }), 'Not used yet');
  assert.equal(stateWord({ state: 'broken', enabled: true }), 'Cannot start');
  assert.equal(stateWord({ state: 'ok', enabled: false }), 'Disabled');
  assert.equal(stateMark({ state: 'ok', enabled: false }), 'off');
  assert.equal(stateMark({ state: 'broken', enabled: true }), 'error');
});

test('an input says what became of its address in words', () => {
  assert.equal(resolveWord('fresh'), 'address received');
  assert.equal(resolveWord('failed'), 'failed');
  assert.equal(resolveReason('provider', "hook `provider` failed: the endpoint answered 503"), 'the endpoint answered 503');
  assert.equal(resolveReason('provider', 'no address for this channel'), 'no address for this channel');
});

const config = {
  hooks: {
    endpoints: [
      { type: 'input_resolve', id: 'provider', url: 'https://x.example/r' },
      { type: 'input_resolve', id: 'scripted', exec: { file: 'r.py' }, enabled: false },
      { type: 'config_validate', id: 'policy', url: 'https://x.example/v' },
      { type: 'epg_fetch', id: 'guide-api', url: 'https://x.example/g' },
    ],
  },
};

test('the hooks of a config are found by hook point', () => {
  assert.deepEqual(hookIds(config, 'input_resolve').map((h) => h.id), ['provider', 'scripted']);
  assert.deepEqual(hookIds(config, 'epg_fetch').map((h) => h.id), ['guide-api']);
  assert.equal(hookIds({}, 'input_resolve').length, 0);
  assert.deepEqual(hookIds(config, 'input_resolve')[1], { id: 'scripted', enabled: false, script: true });
});

test('an EPG source of type hook says which hook it asks', () => {
  assert.equal(sourceKind({ id: 'g', type: 'hook', hook: 'guide-api' }), 'hook');
  assert.equal(guideSentence({ id: 'g', type: 'hook', hook: 'guide-api' }), 'From hook guide-api');
  assert.equal(guideSentence({ id: 'g', type: 'hook' }), 'From a hook, none chosen yet');
});

const none = { disk_error: 0, expired: 0, queue_full: 0, refused: 0, spool_full: 0 };

test('an output row says which hook it takes its address from, with state and reason', () => {
  assert.equal(outputHookLine({ type: 'rtmp', id: '1' }, undefined), null);
  assert.deepEqual(outputHookLine({ type: 'rtmp', resolve: { hook: 'vault' } }, undefined), { hook: 'vault', state: '', reason: '', bad: false });
  const ok = outputHookLine({ type: 'rtmp', resolve: { hook: 'vault' } }, { hook: 'vault', state: 'fresh', at: 1 });
  assert.equal(ok?.state, 'address received');
  const bad = outputHookLine({ type: 'rtmp', resolve: { hook: 'vault' } }, { hook: 'vault', state: 'failed', at: 1, error: 'hook `vault` failed: answered 503' });
  assert.deepEqual(bad, { hook: 'vault', state: 'failed', reason: 'answered 503', bad: true });
  // HLS and DASH bind through `push.resolve`; the server's own report is the last resort.
  assert.equal(outputHookId({ type: 'hls', push: { resolve: { hook: 'cdn' } } }, undefined), 'cdn');
  assert.equal(outputHookId({ type: 'hls' }, { hook: 'seen' }), 'seen');
});

test('the dropped events of a session hook are counted and named', () => {
  assert.equal(droppedTotal({ dropped: none }), 0);
  assert.deepEqual(droppedReasons({ dropped: none }), []);
  const lost = { ...none, queue_full: 2, expired: 1 };
  assert.equal(droppedTotal({ dropped: lost }), 3);
  assert.deepEqual(droppedReasons({ dropped: lost }), ['2 queue full', '1 too old']);
});

test('the bindings of a hook are sorted by what they steer', () => {
  const u = hookUses({ type: 'input_select', bindings: ['select:news', 'select:sport', 'scte35:news', 'balancer', 'exporter:slack', 'news/main', 'epg:g', 'provisioning:p'] });
  assert.deepEqual(u.select, ['news', 'sport']);
  assert.deepEqual(u.scte35, ['news']);
  assert.equal(u.balancer, true);
  assert.deepEqual(u.exporters, ['slack']);
  assert.deepEqual(u.inputs, ['news/main']);
  assert.deepEqual(u.sources, ['g']);
  assert.deepEqual(u.provisioning, ['p']);
  // The streams of an output hook are outputs, not inputs.
  assert.deepEqual(hookUses({ type: 'output_resolve', bindings: ['a/push'] }).outputs, ['a/push']);
});

test('a hook with nothing bound says what is missing, in its own words', () => {
  assert.equal(unusedText({ type: 'input_select', bindings: [] }), 'No stream asks it yet');
  assert.equal(unusedText({ type: 'scte35_decide', bindings: [] }), 'No stream sends its ad breaks to it yet');
  assert.equal(unusedText({ type: 'play_redirect', bindings: [] }), 'The balancer does not ask it yet');
  assert.equal(unusedText({ type: 'alert_enrich', bindings: [] }), 'No alert exporter asks it yet');
  assert.equal(unusedText({ type: 'stream_metadata', bindings: [] }), 'No provisioning source uses it yet');
  // A hook that is told about everything needs no binding.
  assert.equal(unusedText({ type: 'record_done', bindings: [] }), '');
  assert.equal(unusedText({ type: 'config_changed', bindings: [] }), '');
  assert.equal(unusedText({ type: 'input_select', bindings: ['select:news'] }), '');
});

test('the external layer of the failover is told in words with the time that is left', () => {
  const now = 1_000_000;
  const select = { source: 'select' as const, hook: 'night', prefer: 'cheap', avoid: ['dear'], on_air: true, until_ms: now + 240_000 };
  assert.equal(externalNote(select, 'cheap', now), 'Preferred by hook night, 4 min left');
  assert.equal(externalNote(select, 'dear', now), 'Avoided by hook night, 4 min left');
  assert.equal(externalNote(select, 'other', now), null);
  assert.equal(externalNote(null, 'cheap', now), null);
  assert.match(externalLine(select, now), /prefers input cheap \(on air now\), avoids dear, 4 min left/);
  const off = { ...select, on_air: false };
  assert.match(externalLine(off, now), /not on air/);
  const ad = { source: 'scte35' as const, hook: 'ads', prefer: 'slate', on_air: true, until_ms: now + 30_000 };
  assert.equal(externalNote(ad, 'slate', now), 'On air for an ad break from hook ads, 30 s left');
  assert.equal(externalNote(ad, 'main', now), null);
  assert.match(externalLine(ad, now), /An ad break from hook ads shows input slate: on air now, 30 s left/);
  const soon = { ...ad, on_air: false, from_ms: now + 5000 };
  assert.match(externalLine(soon, now), /starts in 5 s/);
  assert.equal(leftWord(now - 5, now), 'running out');
});

test('what an input_select endpoint did for a stream is a sentence', () => {
  const base = { stream: 'news', asked: 3, failed: 0 };
  assert.equal(selectWords({ ...base, outcome: 'advice', prefer: 'cheap', avoid: ['dear'], until: new Date(5 * 60_000).toISOString() }, 0), 'prefers cheap, avoids dear, 5 min left');
  assert.equal(selectWords({ ...base, outcome: 'no_opinion' }, 0), 'has no opinion');
  assert.equal(selectWords({ ...base, outcome: 'failed' }, 0), 'gave no usable answer');
  assert.equal(selectWords({ ...base, outcome: null }, 0), 'not asked yet');
  assert.equal(askedWhy('health'), 'after an input changed health');
  assert.equal(askedWhy(null), '');
});

test('the balancer names the hook as a reason', () => {
  assert.equal(BALANCER_REASON.hook, 'Chosen by a hook');
  assert.equal(BALANCER_REASON.weighted, 'By weight');
});
