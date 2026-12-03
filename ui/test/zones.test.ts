// The zones the settings forms offer: read from the nodes of the cluster config. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { zonesOf } from '../src/lib/zones.ts';

const cfg = {
  cluster: {
    nodes: [{ id: 'n1', zone: 'ams' }, { id: 'n2', zone: 'ams' }, { id: 'n3', zone: 'fra' }, { id: 'n4' }],
    groups: [{ id: 'edge' }],
  },
};

test('zonesOf groups the nodes by zone and skips nodes without one', () => {
  assert.deepEqual(zonesOf(cfg), [{ name: 'ams', nodes: ['n1', 'n2'] }, { name: 'fra', nodes: ['n3'] }]);
  assert.deepEqual(zonesOf({}), []);
});

