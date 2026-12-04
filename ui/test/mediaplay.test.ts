// Playing a library video in the dashboard: which files this browser decodes, the recipe of the
// browser preview and which variant plays instead. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaFile } from '../src/lib/api-types.ts';
import { codecSupport } from '../src/lib/liveplayer.ts';
import { existingPreview, needsPreview, playUrl, playability, playableVariant, playerSource, previewRecipe } from '../src/lib/mediaplay.ts';
import { fileUrl } from '../src/lib/media.ts';

// A Chrome-like browser: H.264, HEVC off, AAC and MP3 on, AC-3 off, MPEG-2 never.
const can = codecSupport((type) => /avc1|mp4a\.40|audio\/mpeg/.test(type));

const video = (over: Partial<MediaFile> = {}): MediaFile => ({
  id: 'm0123456789ab',
  name: 'clip.ts',
  kind: 'video',
  format: 'ts',
  size_bytes: 1000,
  width: 1920,
  height: 1080,
  duration_s: 12.5,
  created_ms: 0,
  path: '/d/media/m0123456789ab.ts',
  thumbnail_url: '/api/v1/media/m0123456789ab/thumbnail',
  used_by: [],
  status: 'ready',
  variants: [],
  used_by_variants: 0,
  ...over,
});

test('H.264 and AAC play; unknown codecs are tried', () => {
  assert.deepEqual(playability(video({ video_codec: 'h264', audio_codec: 'aac' }), can), { state: 'ok' });
  assert.deepEqual(playability(video({ video_codec: 'h264' }), can), { state: 'ok' });
  assert.deepEqual(playability(video(), can), { state: 'unknown' });
});

test('MPEG-2 video is blocked with the codec named; AC-3 audio plays silent', () => {
  const mpeg2 = playability(video({ video_codec: 'mpeg2video', audio_codec: 'mp2' }), can);
  assert.equal(mpeg2.state, 'blocked');
  assert.match('note' in mpeg2 ? mpeg2.note : '', /MPEG-2 video/);
  const ac3 = playability(video({ video_codec: 'h264', audio_codec: 'ac3' }), can);
  assert.equal(ac3.state, 'silent');
  assert.match('note' in ac3 ? ac3.note : '', /AC-3 audio/);
  assert.equal(needsPreview(mpeg2), true);
  assert.equal(needsPreview(ac3), true);
  assert.equal(needsPreview({ state: 'ok' }), false);
  assert.equal(needsPreview({ state: 'unknown' }), false);
});

test('the browser preview re-encodes an unplayable video and only the sound of a playable one', () => {
  assert.deepEqual(previewRecipe({ video_codec: 'h264', height: 1080 }, can), { kind: 'video', video: 'copy', audio: 'aac' });
  assert.deepEqual(previewRecipe({ video_codec: 'mpeg2video', height: 576 }, can), { kind: 'video', video: 'h264', audio: 'aac', height: 480, video_bitrate_kbps: 1200 });
  // A small video keeps its size.
  assert.deepEqual(previewRecipe({ video_codec: 'mpeg2video', height: 360 }, can), { kind: 'video', video: 'h264', audio: 'aac', video_bitrate_kbps: 1200 });
});

test('an existing preview is found by its recipe, a failed one is not', () => {
  const recipe = previewRecipe({ video_codec: 'mpeg2video', height: 576 }, can);
  const v = video({ id: 'mv', parent: 'm0123456789ab', recipe, status: 'processing' });
  assert.equal(existingPreview([v], recipe)?.id, 'mv');
  assert.equal(existingPreview([{ ...v, status: 'failed' }], recipe), undefined);
  assert.equal(existingPreview([{ ...v, recipe: { kind: 'video', video: 'h264', audio: 'aac' } }], recipe), undefined);
});

test('the variant that plays instead is ready and fully decodable', () => {
  const bad = video({ id: 'a', video_codec: 'mpeg2video', audio_codec: 'mp2' });
  const processing = video({ id: 'b', status: 'processing' });
  const good = video({ id: 'c', video_codec: 'h264', audio_codec: 'aac' });
  assert.equal(playableVariant([bad, processing, good], can)?.id, 'c');
  assert.equal(playableVariant([bad, processing], can), undefined);
  // A picture variant never plays.
  assert.equal(playableVariant([{ ...good, kind: 'picture' }], can), undefined);
});

test('the player reads /play of the id, with the length when it is known', () => {
  assert.equal(playUrl({ id: 'm0123456789ab' }), '/api/v1/media/m0123456789ab/play');
  assert.deepEqual(playerSource({ id: 'x', duration_s: 12.5 }, '/u'), { type: 'mpegts', isLive: false, url: '/u', duration: 12500 });
  assert.deepEqual(playerSource({ id: 'x', duration_s: null }, '/u'), { type: 'mpegts', isLive: false, url: '/u' });
});

test('the file address follows a thumbnail address that carries a version', () => {
  assert.equal(fileUrl({ thumbnail_url: '/api/v1/media/m1/thumbnail' }), '/api/v1/media/m1/file');
  assert.equal(fileUrl({ thumbnail_url: '/api/v1/media/m1/thumbnail?v=1700000000000' }), '/api/v1/media/m1/file');
});
