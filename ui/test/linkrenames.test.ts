// The texts of stream renames on the link. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { aliasProgress, followersOf, followersSentence, serverList } from '../src/lib/linkrenames.ts';

test('the followers of a rename plan', () => {
  assert.deepEqual(followersOf(null), []);
  assert.deepEqual(followersOf({ severity: 'local' }), []);
  const plan = { link_followers: [{ server: 'b', kind: 'peer', state: 'follows' }] };
  assert.equal(followersOf(plan).length, 1);
  assert.equal(serverList([{ server: 'b', kind: 'peer' }]), 'b (link peer)');
  assert.equal(
    serverList([
      { server: 'a', kind: 'peer' },
      { server: 'n2', kind: 'node' },
      { server: 'n3', kind: 'node' },
    ]),
    'a (link peer), n2 (cluster node) and n3 (cluster node)',
  );
  assert.match(followersSentence(followersOf(plan)), /^b \(link peer\) pulls this stream .* follows the new id by itself/);
  assert.equal(followersSentence([]), '');
});

test('who followed an alias', () => {
  const alias = {
    from: 'ch1',
    to: 'sport',
    at_ms: 1,
    until_ms: 2,
    dependents: { c: { kind: 'peer' as const }, b: { kind: 'peer' as const, followed_ms: 5 }, a: { kind: 'node' as const } },
  };
  assert.deepEqual(aliasProgress(alias), { followed: ['b'], pending: ['a', 'c'] });
});
