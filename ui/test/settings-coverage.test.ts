// keysFor: the last group of a path takes the keys no group names, but a group on a deeper path
// (`settings.geoip`) claims its child key, so that key is not drawn twice.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { SECTIONS, keysFor } from '../src/lib/settings.ts';

const settingsGroups = SECTIONS.flatMap((s) => s.groups ?? []).filter((g) => g.path === 'settings');

test('the leftover group of settings does not repeat geoip', () => {
  const last = settingsGroups[settingsGroups.length - 1];
  const keys = keysFor(last, ['clearkey_licence', 'geoip', 'someNewKey']);
  assert.ok(!keys.includes('geoip'));
  assert.ok(keys.includes('someNewKey'));
});

test('no settings key is drawn by more than one group', () => {
  const all = ['clearkey_licence', 'geoip', 'dvr', 'sessions', 'media', 'threads'];
  const seen = settingsGroups.flatMap((g) => keysFor(g, all));
  assert.equal(new Set(seen).size, seen.length);
  assert.ok(!seen.includes('geoip'));
});
