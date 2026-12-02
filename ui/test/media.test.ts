// The media library and the bulk "Set fallback": reading library files, sorting dropped files,
// and the change set_fallback makes to a stream (mirrors crates/gammity-api/src/routes/bulk_fallback.rs).
// Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaFile } from '../src/lib/api-types.ts';
import { applyFallback, fallbackIndex, fallbackSkip, previewFallback, type FallbackSpec } from '../src/lib/bulkfallback.ts';
import { initialValues, recipeOf, splitStreams } from '../src/lib/bulkrecipes.ts';
import { acceptOf, detailText, findByPath, pickFiles, usedStreams, usedText } from '../src/lib/media.ts';

const file = (over: Partial<MediaFile> = {}): MediaFile => ({
  id: 'm0123456789ab',
  name: 'slate.png',
  kind: 'picture',
  format: 'png',
  size_bytes: 2048,
  width: 1920,
  height: 1080,
  duration_s: null,
  created_ms: 0,
  path: '/var/lib/gammity/media/m0123456789ab.png',
  thumbnail_url: '/api/v1/media/m0123456789ab/thumbnail',
  used_by: [],
  ...over,
});

test('library files are found by their path and described', () => {
  const items = [file(), file({ id: 'm1', path: '/x/m1.ts', kind: 'video' })];
  assert.equal(findByPath(items, '/x/m1.ts')?.id, 'm1');
  assert.equal(findByPath(items, '/nope'), undefined);
  assert.equal(findByPath(items, ''), undefined);
  assert.equal(detailText(file(), (n) => `${n} B`), '1920×1080 · 2048 B');
  assert.equal(detailText(file({ width: null, height: null, duration_s: 62.4 }), (n) => `${n} B`), '1:02 · 2048 B');
});

test('used by counts streams, not inputs', () => {
  assert.equal(usedText(file()), 'Not used');
  const two = file({ used_by: [{ stream: 'a', input: 'fallback' }, { stream: 'a', input: 'slate' }, { stream: 'b', input: 'fallback' }] });
  assert.equal(usedText(two), 'Used by 2 streams');
  assert.deepEqual(usedStreams(two), ['a', 'b']);
  assert.equal(usedText(file({ used_by: [{ stream: 'a', input: 'f' }] })), 'Used by 1 stream');
});

test('dropped files are sorted before anything is sent', () => {
  const mk = (name: string, size = 10) => ({ name, size }) as File;
  const limits = { picture: 100, video: 1000 };
  const r = pickFiles([mk('a.PNG'), mk('b.mp4'), mk('c.txt'), mk('d.jpg', 500), mk('e.ts', 999)], undefined, limits);
  assert.deepEqual(r.accepted.map((f) => f.name), ['a.PNG', 'b.mp4', 'e.ts']);
  assert.deepEqual(r.refused.map((f) => f.name), ['c.txt', 'd.jpg']);
  const pic = pickFiles([mk('a.png'), mk('b.ts')], 'picture', limits);
  assert.deepEqual(pic.accepted.map((f) => f.name), ['a.png']);
  assert.match(pic.refused[0].reason, /picture/);
  assert.match(acceptOf('video'), /\.ts/);
  assert.doesNotMatch(acceptOf('picture'), /\.ts/);
});

const udp = (id: string, more: Record<string, unknown> = {}) => ({ type: 'udp', id, address: '239.1.1.1', port: 5000, ...more });
const pic: FallbackSpec = { kind: 'picture', path: '/m/p.png', text: 'Back soon' };
const vid: FallbackSpec = { kind: 'video', path: '/m/v.ts' };

test('a fallback is the last slate, or the last looping file behind another input', () => {
  assert.equal(fallbackIndex([udp('a'), { type: 'image', id: 's', path: '/x' }]), 1);
  assert.equal(fallbackIndex([udp('a'), { type: 'file', id: 'f', path: '/x' }]), 1);
  assert.equal(fallbackIndex([udp('a'), { type: 'file', id: 'f', path: '/x', loop: false }]), undefined);
  assert.equal(fallbackIndex([{ type: 'file', id: 'f', path: '/x' }]), undefined);
  assert.equal(fallbackIndex([]), undefined);
});

test('set fallback appends, replaces and removes', () => {
  const plain = { id: 'a', inputs: [udp('main')] };
  const added = applyFallback(plain, pic) as { inputs: Record<string, unknown>[] };
  assert.deepEqual(added.inputs[1], { id: 'fallback', type: 'image', path: '/m/p.png', text: 'Back soon' });
  assert.equal(plain.inputs.length, 1, 'the stream itself is not changed');

  const had = { id: 'b', inputs: [udp('main'), { type: 'image', id: 'slate', path: '/old.png', timeout_s: 9, priority: 7, enabled: false }] };
  const replaced = applyFallback(had, vid) as { inputs: Record<string, unknown>[] };
  assert.equal(replaced.inputs.length, 2);
  assert.deepEqual(replaced.inputs[1], { id: 'slate', type: 'file', path: '/m/v.ts', enabled: false, timeout_s: 9, priority: 7 });

  const removed = applyFallback(had, { kind: 'none' }) as { inputs: unknown[] };
  assert.equal(removed.inputs.length, 1);
});

test('the id and the priority of an appended fallback stay free and lowest', () => {
  const taken = { id: 'c', inputs: [udp('fallback', { priority: 4 })] };
  const out = applyFallback(taken, vid) as { inputs: Record<string, unknown>[] };
  assert.equal(out.inputs[1].id, 'fallback-2');
  assert.equal(out.inputs[1].priority, 5);
});

test('renditions, lone slates and streams without a fallback are left out', () => {
  const rendition = { id: 'r', inputs: [{ type: 'transcode', id: 't', transcoder: 'ladder' }] };
  assert.match(fallbackSkip(rendition, pic) ?? '', /rendition of transcoder ladder/);
  assert.equal(applyFallback(rendition, pic), rendition);
  const off = { id: 'r2', inputs: [{ type: 'transcode', id: 't', transcoder: 'ladder', enabled: false }] };
  assert.equal(fallbackSkip(off, pic), undefined);
  const lone = { id: 's', inputs: [{ type: 'image', id: 'only', path: '/x.png' }] };
  assert.match(fallbackSkip(lone, { kind: 'none' }) ?? '', /only input/);
  assert.equal(fallbackSkip(lone, pic), undefined);
  assert.match(fallbackSkip({ id: 'n', inputs: [udp('a')] }, { kind: 'none' }) ?? '', /no fallback/);
  assert.match(fallbackSkip({ id: 'e', inputs: [] }, pic) ?? '', /no inputs/);
});

test('the review shows each stream before and after', () => {
  const config = { streams: [{ id: 'a', inputs: [udp('main')] }, { id: 'b', inputs: [udp('main')] }] };
  const p = previewFallback(config, ['a', 'b', 'gone'], pic);
  assert.deepEqual(p.map((x) => x.id), ['a', 'b']);
  assert.notEqual(p[0].before, p[0].after);
  assert.match(p[0].after, /"path": "\/m\/p.png"/);
});

test('the recipe builds the request and leaves streams out', () => {
  const def = recipeOf('fallback');
  assert.ok(def);
  const none = def.build({ ...initialValues(def), kind: 'picture' }, { count: 2 });
  assert.match(none.errors[0], /choose a picture/);
  const ok = def.build({ ...initialValues(def), kind: 'picture', media: 'm0123456789ab', media_path: '/m/p.png', text: ' Back soon ' }, { count: 2 });
  assert.deepEqual(ok.errors, []);
  assert.deepEqual(ok.action, {
    action: 'set_fallback',
    fallback: { kind: 'picture', media: 'm0123456789ab', text: 'Back soon' },
    spec: { kind: 'picture', path: '/m/p.png', text: 'Back soon' },
  });
  const config = { streams: [{ id: 'a', inputs: [udp('main')] }, { id: 'r', inputs: [{ type: 'transcode', id: 't', transcoder: 'x' }] }] };
  const { keep, skipped } = splitStreams(config, ['a', 'r'], ok);
  assert.deepEqual(keep, ['a']);
  assert.equal(skipped[0].id, 'r');
  const removal = def.build({ ...initialValues(def), kind: 'none' }, { count: 1 });
  assert.deepEqual(removal.errors, []);
  assert.deepEqual(removal.action, { action: 'set_fallback', fallback: { kind: 'none' }, spec: { kind: 'none' } });
});
