// The id rules of new entries. The same cases are in `crates/gammity-config/src/ids.rs`: the
// dashboard prefills an id with these rules and the API makes one by the same rules when a
// create request has none, so the two must agree. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { ID_PATTERN, IdFollower, idFromName, newEntryId, numberedId, slugId, typeBase, uniqueId } from '../src/lib/ids.ts';

test('slugs', () => {
  assert.equal(slugId('Sky News HD'), 'sky-news-hd');
  assert.equal(slugId('NPO 1'), 'npo-1');
  assert.equal(slugId('  Één  &  Twee!! '), 'een-twee');
  assert.equal(slugId('Straße Œuvre'), 'strasse-oeuvre');
  assert.equal(slugId('---'), '');
  assert.equal(slugId('日本語'), '');
  const long = slugId('x'.repeat(100));
  assert.equal(long.length, 64);
  assert.ok(ID_PATTERN.test(long));
  // A cut inside a run of dashes leaves no dash at the end.
  assert.equal(slugId(`${'x'.repeat(63)} y`), 'x'.repeat(63));
});

test('unique ids: the base, then base-2, base-3', () => {
  assert.equal(uniqueId('hls', []), 'hls');
  assert.equal(uniqueId('hls', ['hls']), 'hls-2');
  assert.equal(uniqueId('hls', ['hls', 'hls-2', 'hls-3']), 'hls-4');
  assert.equal(uniqueId('udp', ['hls']), 'udp');
  assert.equal(uniqueId('', []), 'item');
  const long = 'a'.repeat(64);
  // A base is cut to leave room for a number.
  const id = uniqueId(long, []);
  assert.equal(id, 'a'.repeat(60));
  const next = uniqueId(long, [id]);
  assert.equal(next, `${'a'.repeat(60)}-2`);
  assert.ok(ID_PATTERN.test(next));
});

test('numbered ids: base-1, base-2', () => {
  assert.equal(numberedId('newcamd', []), 'newcamd-1');
  assert.equal(numberedId('newcamd', ['newcamd-1', 'newcamd-2']), 'newcamd-3');
  assert.equal(numberedId('Key Provider', []), 'key-provider-1');
  assert.equal(numberedId('', []), 'item-1');
  assert.ok(ID_PATTERN.test(numberedId('a'.repeat(100), [])));
});

test('the id of a new entry follows its name', () => {
  assert.equal(newEntryId('NPO 1', 'stream', []), 'npo-1');
  assert.equal(newEntryId('NPO 1', 'stream', ['npo-1']), 'npo-1-2');
  assert.equal(newEntryId(undefined, 'stream', []), 'stream-1');
  assert.equal(newEntryId('  ', 'stream', ['stream-1']), 'stream-2');
  assert.equal(newEntryId('***', 'adapter', []), 'adapter-1');
  assert.equal(idFromName('NPO 1', 'stream-1', []), 'npo-1');
  assert.equal(idFromName('', 'stream-1', []), 'stream-1');
});

test('typed entries are called after their type', () => {
  assert.equal(typeBase('http_ts'), 'http');
  assert.equal(typeBase('hls'), 'hls');
  assert.equal(typeBase('rtmp_push'), 'rtmp_push');
  assert.equal(typeBase('UDP Out'), 'udp-out');
  // Outputs of one stream: hls, hls-2, udp, udp-2.
  const taken: string[] = [];
  for (const tag of ['hls', 'hls', 'udp', 'udp', 'http_ts']) taken.push(uniqueId(typeBase(tag), taken));
  assert.deepEqual(taken, ['hls', 'hls-2', 'udp', 'udp-2', 'http']);
});

test('the id follows the name until it is edited by hand', () => {
  const f = new IdFollower('stream-1');
  assert.equal(f.next('stream-1', undefined, []), null);
  assert.equal(f.next('stream-1', 'NPO 1', []), 'npo-1');
  assert.equal(f.next('npo-1', 'NPO 1 HD', []), 'npo-1-hd');
  assert.equal(f.next('npo-1-hd', '', []), 'stream-1');
  assert.equal(f.next('stream-1', 'Other', ['other']), 'other-2');
  // An id typed by hand ends the following for good.
  assert.equal(f.next('mine', 'Yet another', []), null);
  assert.equal(f.next('mine', 'Yet another', []), null);
  assert.equal(f.stopped, true);
});
