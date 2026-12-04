// The pure helpers of the Viewer tokens block. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { algText, canRemoveKey, hasPublicKeys, jwksUrl, keyStateText, OVERLAPS, playLinks } from '../src/lib/viewertokens.ts';

test('key state wording', () => {
  assert.equal(keyStateText({ state: 'signing' }), 'Signing');
  assert.equal(keyStateText({ state: 'active' }), 'Active');
  assert.equal(keyStateText({ state: 'retired' }), 'Retired');
  assert.match(keyStateText({ state: 'retiring', retire_at: 1_800_000_000 }), /^Retiring until \d{2} \w{3} 2027/);
  assert.equal(keyStateText({ state: 'retiring' }), 'Retiring');
});

test('only a key that does not sign, and not the last one, can be removed', () => {
  assert.equal(canRemoveKey({ state: 'signing' }, 3), false);
  assert.equal(canRemoveKey({ state: 'retired' }, 1), false);
  assert.equal(canRemoveKey({ state: 'retired' }, 2), true);
  assert.equal(canRemoveKey({ state: 'retiring' }, 2), true);
});

test('play links', () => {
  const links = playLinks('https://tv.example.com', 'news 1', 'a.b.c');
  assert.equal(links[0]?.url, 'https://tv.example.com/play/news%201?token=a.b.c');
  assert.equal(links[1]?.url, 'https://tv.example.com/hls/news%201/index.m3u8?token=a.b.c');
  assert.deepEqual(playLinks('https://x', '', 't'), []);
});

test('overlaps, algorithms and the JWKS address', () => {
  assert.deepEqual(OVERLAPS.map((o) => o.seconds), [3600, 86400, 604800, 0]);
  assert.equal(algText('ed25519'), 'Ed25519');
  assert.equal(algText('hs256'), 'HS256');
  assert.equal(jwksUrl('https://tv.example.com', 'viewers'), 'https://tv.example.com/api/v1/access/signed/viewers/jwks');
  assert.equal(hasPublicKeys([{ alg: 'hs256', state: 'signing' }]), false);
  assert.equal(hasPublicKeys([{ alg: 'ed25519', state: 'retired' }]), false);
  assert.equal(hasPublicKeys([{ alg: 'ed25519', state: 'active' }]), true);
});
