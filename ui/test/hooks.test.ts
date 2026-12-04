// Unit test of the hook words and lookups: `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { droppedReasons, droppedTotal, hookIds, outputHookId, outputHookLine, resolveReason, resolveWord, stateMark, stateWord } from '../src/lib/hookview.ts';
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
