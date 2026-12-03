import { test } from 'node:test';
import assert from 'node:assert/strict';
import { removalConfirm, removedEntries } from '../src/lib/removed.ts';

test('a removed entry of an id list is named', () => {
  const before = { softcam: [{ id: 'a' }, { id: 'b' }] };
  const after = { softcam: [{ id: 'a' }] };
  assert.deepEqual(removedEntries(before, after), ['softcam b']);
});

test('nested lists, names and listen addresses count too', () => {
  const before = { auth: { users: [{ name: 'x' }, { name: 'y' }] }, http: { listeners: [{ bind: '0.0.0.0:80' }] } };
  const after = { auth: { users: [{ name: 'y' }] }, http: {} };
  assert.deepEqual(removedEntries(before, after), ['auth.users x', 'http.listeners 0.0.0.0:80']);
});

test('adding or editing entries removes nothing; scalar lists are not entries', () => {
  const before = { softcam: [{ id: 'a', port: 1 }], tags: ['x', 'y'] };
  const after = { softcam: [{ id: 'a', port: 2 }, { id: 'c' }], tags: ['x'] };
  assert.deepEqual(removedEntries(before, after), []);
});

test('a whole section that goes removes its entries; unnamed entries are counted', () => {
  assert.deepEqual(removedEntries({ softcam: [{ id: 'a' }] }, {}), ['softcam a']);
  assert.deepEqual(removedEntries({ rules: [{ x: 1 }, { x: 2 }] }, { rules: [{ x: 1 }] }), ['rules']);
});

test('the confirmation names at most five', () => {
  const c = removalConfirm(['a', 'b', 'c', 'd', 'e', 'f']);
  assert.equal(c.title, 'Remove 6 entries?');
  assert.match(c.text, /a, b, c, d, e and 1 more/);
});
