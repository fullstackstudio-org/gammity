// Unit test of the DRM helpers of the dashboard: `npm run test:unit` (Node runs TypeScript directly).
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { ago, defaultSystems, drmIssues, failedClosed, providersOf, supportedSystems, systemsAfterProviderChange } from '../src/lib/drm.ts';

const config = {
  drm: {
    providers: [
      { id: 'studio', type: 'static', keys: [{ key_id: 'a', key: '***' }], pssh: { widevine: 'AAAA' } },
      { id: 'multi', type: 'static', keys: [{}, {}], pssh: {} },
      { id: 'kms', type: 'cpix', preset: 'buydrm', token: '***' },
      { id: 'wv', type: 'widevine' },
      { id: 'pr', type: 'playready' },
      { id: '', type: 'static' },
      { id: 'odd', type: 'nope' },
    ],
  },
};

test('providers are read from the config and what they give follows their type', () => {
  const ps = providersOf(config);
  assert.deepEqual(ps.map((p) => p.id), ['studio', 'multi', 'kms', 'wv', 'pr']);
  const by = (id: string) => ps.find((p) => p.id === id);
  assert.deepEqual(supportedSystems(by('studio')), ['clearkey', 'widevine']);
  assert.deepEqual(supportedSystems(by('multi')), ['clearkey']);
  assert.deepEqual(supportedSystems(by('kms')), ['widevine', 'playready', 'fairplay']);
  assert.deepEqual(supportedSystems(by('wv')), ['widevine']);
  assert.deepEqual(supportedSystems(by('pr')), ['playready']);
  assert.deepEqual(supportedSystems(undefined), []);
  assert.deepEqual(defaultSystems(by('kms')), ['widevine', 'playready']);
  assert.deepEqual(systemsAfterProviderChange(['clearkey', 'widevine'], by('kms')), ['widevine']);
  assert.deepEqual(systemsAfterProviderChange(['clearkey'], by('pr')), ['playready']);
  assert.deepEqual(providersOf(undefined), []);
});

test('the checks of an output drm block say what the server would refuse', () => {
  const ps = providersOf(config);
  const dash = { kind: 'dash' as const };
  assert.deepEqual(drmIssues(null, ps, dash), []);
  assert.deepEqual(drmIssues({ provider: 'kms', systems: ['widevine', 'playready'] }, ps, dash), []);
  assert.match(drmIssues({ provider: '' }, ps, dash)[0].message, /Pick a key provider/);
  assert.match(drmIssues({ provider: 'gone' }, ps, dash)[0].message, /No key provider "gone"/);
  assert.match(drmIssues({ provider: 'kms', systems: ['clearkey'] }, ps, dash)[0].message, /static provider only/);
  assert.match(drmIssues({ provider: 'kms', systems: ['fairplay'] }, ps, dash)[0].message, /cbcs/);
  assert.deepEqual(drmIssues({ provider: 'kms', scheme: 'cbcs', systems: ['fairplay'] }, ps, dash), []);
  assert.match(drmIssues({ provider: 'wv', systems: ['fairplay'], scheme: 'cbcs' }, ps, dash)[0].message, /key server/);
  assert.match(drmIssues({ provider: 'multi', systems: ['widevine'] }, ps, dash)[0].message, /no Widevine pssh/);
  assert.match(drmIssues({ provider: 'kms', systems: [] }, ps, dash)[0].message, /at least one/);
  assert.match(drmIssues({ provider: 'kms', systems: ['widevine', 'widevine'] }, ps, dash)[0].message, /twice/);
  const warn = drmIssues({ provider: 'studio', rotate_s: 60 }, ps, dash);
  assert.equal(warn.length, 1);
  assert.equal(warn[0].warn, true);
  assert.deepEqual(drmIssues({ provider: 'multi', rotate_s: 60 }, ps, dash), []);
});

test('HLS needs fMP4 and no AES-128 next to drm', () => {
  const ps = providersOf(config);
  const ok = { provider: 'studio' };
  assert.match(drmIssues(ok, ps, { kind: 'hls' })[0].message, /fMP4/);
  assert.deepEqual(drmIssues(ok, ps, { kind: 'hls', container: 'fmp4' }), []);
  assert.match(drmIssues(ok, ps, { kind: 'hls', container: 'fmp4', hasEncryption: true })[0].message, /AES-128/);
});

test('an output that has no key says so, other failures stay plain', () => {
  assert.equal(failedClosed({ state: 'failed', reason: 'DRM key provider "kms": timed out' }), true);
  assert.equal(failedClosed({ state: 'failed', reason: 'DRM key provider "kms" gave no key for 600 s (max_stale_s): x' }), true);
  assert.equal(failedClosed({ state: 'failed', reason: 'no key for key period 12' }), true);
  assert.equal(failedClosed({ state: 'failed', reason: 'cannot bind' }), false);
  assert.equal(failedClosed({ state: 'running', reason: 'DRM key provider "kms": x' }), false);
  assert.equal(failedClosed(undefined), false);
});

test('times are told as how long ago', () => {
  const now = 1_000_000_000;
  assert.equal(ago(null, now), 'never');
  assert.equal(ago(now - 2000, now), 'just now');
  assert.equal(ago(now - 30_000, now), '30 s ago');
  assert.equal(ago(now - 600_000, now), '10 min ago');
  assert.equal(ago(now - 5 * 3_600_000, now), '5 h ago');
});
