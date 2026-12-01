// The decisions behind the Updates block: which state the updater is in and whether a release is an
// upgrade (the dashboard never offers a downgrade). Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { compareVersions, isUpgrade, parseVersion, tag, updaterState } from '../src/lib/updatestate.ts';

const file = (state: string) => ({ format: 1, state, updated_at_ms: 1 }) as never;

test('the updater state has one next step each', () => {
  assert.equal(updaterState(undefined), 'unknown');
  assert.equal(updaterState({ enabled: true, helper: false }), 'no_helper');
  assert.equal(updaterState({ enabled: false, helper: false }), 'no_helper');
  assert.equal(updaterState({ enabled: false, helper: true }), 'api_off');
  assert.equal(updaterState({ enabled: true, helper: true }), 'ready');
  assert.equal(updaterState({ enabled: true, helper: true, run: file('downloading') }), 'running');
  assert.equal(updaterState({ enabled: true, helper: true, run: file('done') }), 'ready');
  assert.equal(updaterState({ enabled: true, helper: true, run: file('rolled_back') }), 'ready');
});

test('versions compare like semver, pre-releases below their release', () => {
  assert.deepEqual(parseVersion('v1.2.3')?.nums, [1, 2, 3]);
  assert.equal(parseVersion('latest'), null);
  assert.ok((compareVersions('v0.5.0', 'v0.4.9') ?? 0) > 0);
  assert.ok((compareVersions('v0.10.0', 'v0.9.0') ?? 0) > 0);
  assert.ok((compareVersions('v1.0.0-rc.1', 'v1.0.0') ?? 0) < 0);
  assert.ok((compareVersions('v1.0.0-rc.10', 'v1.0.0-rc.2') ?? 0) > 0);
  assert.equal(compareVersions('v1.0.0', '1.0.0'), 0);
  assert.equal(compareVersions('v1.0.0', 'nonsense'), null);
});

test('only a strictly newer, readable version is an upgrade', () => {
  assert.equal(isUpgrade('v0.5.0', '0.4.0'), true);
  assert.equal(isUpgrade('v0.4.0', '0.4.0'), false);
  assert.equal(isUpgrade('v0.3.0', '0.4.0'), false);
  assert.equal(isUpgrade('v0.4.0-rc.1', '0.4.0'), false);
  assert.equal(isUpgrade('main', '0.4.0'), false);
  assert.equal(isUpgrade(null, '0.4.0'), false);
  assert.equal(tag('0.4.0'), 'v0.4.0');
  assert.equal(tag('v0.4.0'), 'v0.4.0');
});
