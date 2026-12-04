// The Transcoders tab of the Streams section: hidden by default, shown by the feature switch or by
// an existing shared transcoder, and always present while its own page is open.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { featureOn, multiplexesTabShown, streamsTabs, transcodersTabShown } from '../src/lib/nav.ts';

test('the tab is hidden by default and for a server that does not know ui.features', () => {
  assert.equal(transcodersTabShown(null), false);
  assert.equal(transcodersTabShown({}), false);
  assert.equal(transcodersTabShown({ ui: {} }), false);
  assert.equal(transcodersTabShown({ ui: { features: {} }, transcoders: [] }), false);
});

test('the switch or an existing shared transcoder shows it', () => {
  assert.equal(transcodersTabShown({ ui: { features: { transcoders: true } } }), true);
  assert.equal(transcodersTabShown({ transcoders: [{ id: 'ladder' }] }), true);
});

test('streamsTabs leaves the tab out unless asked, but keeps it on its own page', () => {
  const keys = (path: string, show?: boolean) => streamsTabs(path, show).map((t) => t.key);
  assert.deepEqual(keys('/streams'), ['streams', 'multiplexes', 'media', 'provisioning']);
  assert.deepEqual(keys('/streams', true), ['streams', 'multiplexes', 'transcoders', 'media', 'provisioning']);
  assert.deepEqual(keys('/transcoders'), ['streams', 'multiplexes', 'transcoders', 'media', 'provisioning']);
  assert.equal(streamsTabs('/transcoders').find((t) => t.key === 'transcoders')?.active, true);
});

test('the Multiplexes tab is on by default, off by the switch, and kept by existing multiplexes', () => {
  assert.equal(multiplexesTabShown(null), true);
  assert.equal(multiplexesTabShown({}), true);
  assert.equal(multiplexesTabShown({ ui: { features: {} } }), true);
  assert.equal(multiplexesTabShown({ ui: { features: { multiplexes: false } } }), false);
  assert.equal(multiplexesTabShown({ ui: { features: { multiplexes: false } }, multiplexes: [] }), false);
  assert.equal(multiplexesTabShown({ ui: { features: { multiplexes: false } }, multiplexes: [{ id: 'm1' }] }), true);
  const keys = (path: string, mux: boolean) => streamsTabs(path, false, mux).map((t) => t.key);
  assert.deepEqual(keys('/streams', false), ['streams', 'media', 'provisioning']);
  assert.deepEqual(keys('/multiplexes', false), ['streams', 'multiplexes', 'media', 'provisioning']);
});

test('featureOn: mosaic is off and tags are on by default', () => {
  assert.equal(featureOn(null, 'mosaic'), false);
  assert.equal(featureOn({ ui: {} }, 'tags'), true);
  assert.equal(featureOn({ ui: { features: { mosaic: true } } }, 'mosaic'), true);
  assert.equal(featureOn({ ui: { features: { tags: false } } }, 'tags'), false);
});
