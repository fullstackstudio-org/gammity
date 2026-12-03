// The media library and the bulk "Set fallback": reading library files, sorting dropped files,
// and the change set_fallback makes to a stream (mirrors crates/gammity-api/src/routes/bulk_fallback.rs).
// Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaFile } from '../src/lib/api-types.ts';
import { applyFallback, fallbackIndex, fallbackSkip, previewFallback, type FallbackSpec } from '../src/lib/bulkfallback.ts';
import { initialValues, recipeOf, splitStreams } from '../src/lib/bulkrecipes.ts';
import { acceptOf, arrange, deleteBlock, detailText, findByPath, GLOBAL_FALLBACK, libraryName, metaText, pickFiles, STREAM_FALLBACK, useRows, usedStreams, usedText } from '../src/lib/media.ts';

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

test('the global fallback and a stream fallback count as use, and block deleting', () => {
  const g = file({ used_by: [{ stream: '', input: GLOBAL_FALLBACK }] });
  assert.equal(usedText(g), 'Global fallback');
  assert.deepEqual(usedStreams(g), []);
  assert.equal(deleteBlock(g), 'Global fallback: remove it there first');
  const both = file({ used_by: [{ stream: 'a', input: STREAM_FALLBACK }, { stream: '', input: GLOBAL_FALLBACK }, { stream: 'b', input: 'slate' }] });
  assert.equal(usedText(both), 'Used by 2 streams and as global fallback');
  assert.equal(deleteBlock(both), 'Used by 2 streams and as global fallback: remove it there first');
  assert.equal(deleteBlock(file()), undefined);
  const rows = useRows(both);
  assert.equal(rows[0].stream, '', 'the global fallback comes first');
  assert.deepEqual(rows.map((r) => r.role.split(' ')[0]), ['Global', 'Fallback', 'Input']);
});

test('the grid is searched, filtered and sorted', () => {
  const items = [
    file({ id: 'm1', name: 'Slate 10.png', size_bytes: 10, created_ms: 1 }),
    file({ id: 'm2', name: 'slate 2.png', size_bytes: 30, created_ms: 3, used_by: [{ stream: 'a', input: 'f' }] }),
    file({ id: 'm3', name: 'Loop.ts', kind: 'video', format: 'ts', size_bytes: 20, created_ms: 2 }),
  ];
  const ids = (l: MediaFile[]) => l.map((m) => m.id);
  assert.deepEqual(ids(arrange(items, '', 'all', 'newest')), ['m2', 'm3', 'm1']);
  assert.deepEqual(ids(arrange(items, '', 'all', 'name')), ['m3', 'm2', 'm1'], 'natural order: 2 before 10');
  assert.deepEqual(ids(arrange(items, '', 'all', 'size')), ['m2', 'm3', 'm1']);
  assert.deepEqual(ids(arrange(items, 'SLATE', 'all', 'name')), ['m2', 'm1']);
  assert.deepEqual(ids(arrange(items, '', 'video', 'name')), ['m3']);
  assert.deepEqual(ids(arrange(items, '', 'unused', 'name')), ['m3', 'm1']);
  assert.equal(metaText(file({ format: 'png' }), (n) => `${n} B`), 'PNG · 1920×1080 · 2048 B');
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
const pic: FallbackSpec = { kind: 'picture', path: '/m/p.png' };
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
  assert.deepEqual(added.inputs[1], { id: 'fallback', type: 'image', path: '/m/p.png' });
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
});

test('a stream without inputs gets the fallback as its only input', () => {
  for (const empty of [{ id: 'e', inputs: [] }, { id: 'e2' }]) {
    assert.equal(fallbackSkip(empty, pic), undefined);
    const out = applyFallback(empty, pic) as { inputs: Record<string, unknown>[] };
    assert.deepEqual(out.inputs, [{ id: 'fallback', type: 'image', path: '/m/p.png' }]);
    const video = applyFallback(empty, vid) as { inputs: Record<string, unknown>[] };
    assert.deepEqual(video.inputs, [{ id: 'fallback', type: 'file', path: '/m/v.ts' }]);
  }
  // Nothing to remove there.
  assert.match(fallbackSkip({ id: 'e', inputs: [] }, { kind: 'none' }) ?? '', /no fallback/);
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
  const ok = def.build({ ...initialValues(def), kind: 'picture', media: 'm0123456789ab', media_path: '/m/p.png' }, { count: 2 });
  assert.deepEqual(ok.errors, []);
  assert.deepEqual(ok.action, {
    action: 'set_fallback',
    fallback: { kind: 'picture', media: 'm0123456789ab' },
    spec: { kind: 'picture', path: '/m/p.png' },
  });
  const config = { streams: [{ id: 'a', inputs: [udp('main')] }, { id: 'r', inputs: [{ type: 'transcode', id: 't', transcoder: 'x' }] }] };
  const { keep, skipped } = splitStreams(config, ['a', 'r'], ok);
  assert.deepEqual(keep, ['a']);
  assert.equal(skipped[0].id, 'r');
  const removal = def.build({ ...initialValues(def), kind: 'none' }, { count: 1 });
  assert.deepEqual(removal.errors, []);
  assert.deepEqual(removal.action, { action: 'set_fallback', fallback: { kind: 'none' }, spec: { kind: 'none' } });
});

test('libraryName: the display name of a library file, else the path itself', () => {
  const items = [file({ path: '/data/media/m0123456789ab.png', name: 'iptv-slate-outage-720p.png' })];
  assert.equal(libraryName(items, '/data/media/m0123456789ab.png'), 'iptv-slate-outage-720p.png');
  assert.equal(libraryName(items, '/elsewhere/own.png'), '/elsewhere/own.png');
  assert.equal(libraryName([], '/data/media/m0123456789ab.png'), '/data/media/m0123456789ab.png');
});

// ---- bulk actions: delete plan, skip text, kinds -----------------------------------------------

import { deleteResult, planDelete, skipText, splitKinds, whereUsed } from '../src/lib/mediabulk.ts';

test('a bulk delete skips files in use, also through a variant, and counts the variants that go along', () => {
  const free = file({ id: 'm1', name: 'free.png' });
  const used = file({ id: 'm2', name: 'slate.png', used_by: [{ stream: 'npo1', input: 'fallback' }] });
  const viaVariant = file({ id: 'm3', name: 'clip.ts', kind: 'video', variants: ['v1'] });
  const variant = file({ id: 'v1', name: 'clip 720p', kind: 'video', parent: 'm3', used_by: [{ stream: '', input: GLOBAL_FALLBACK }] });
  const withKids = file({ id: 'm4', name: 'kids.png', variants: ['v2', 'v3'] });
  const items = [free, used, viaVariant, variant, withKids, file({ id: 'v2', parent: 'm4' }), file({ id: 'v3', parent: 'm4' })];
  const plan = planDelete([free, used, viaVariant, withKids], items);
  assert.deepEqual(plan.remove.map((f) => f.id), ['m1', 'm4']);
  assert.equal(plan.variants, 2);
  assert.deepEqual(plan.skipped.map((s) => [s.file.id, s.reason]), [['m2', 'stream npo1'], ['m3', 'global fallback']]);
  assert.equal(skipText(plan.skipped), '2 in use, skipped: slate.png (stream npo1), clip.ts (global fallback)');
  assert.equal(skipText([]), '');
});

test('where a file is used, in words', () => {
  assert.equal(whereUsed({ used_by: [{ stream: 'a', input: 'x' }, { stream: 'b', input: 'x' }] }), 'streams a, b');
  assert.equal(whereUsed({ used_by: [{ stream: 'a', input: 'x' }, { stream: '', input: GLOBAL_FALLBACK }] }), 'stream a and global fallback');
});

test('ticked files split per kind, and the delete toast tells what happened', () => {
  const kinds = splitKinds([file({ id: 'a' }), file({ id: 'b', kind: 'video' }), file({ id: 'c' })]);
  assert.deepEqual([kinds.picture.length, kinds.video.length], [2, 1]);
  assert.deepEqual(deleteResult(3, 0, 0), { tone: 'ok', text: '3 files deleted.' });
  assert.deepEqual(deleteResult(1, 1, 2), { tone: 'warn', text: '1 file deleted, 1 failed, 2 in use, skipped.' });
});
