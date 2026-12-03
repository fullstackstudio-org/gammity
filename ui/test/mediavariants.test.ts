// Media variants: recipes in words, the size presets and checks, the one-click suggestions and the
// version choice of the pickers. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaItem, Recipe } from '../src/lib/media.ts';
import { displayName, familyUse, variantNote, variantsOf, withFamilyUse } from '../src/lib/media.ts';
import {
  clipDefaults,
  clipRecipe,
  confirmDetail,
  confirmQuestion,
  frameDefaults,
  frameRecipe,
  kbpsText,
  pictureDefaults,
  pictureRecipe,
  progressText,
  recipeSummary,
  sameRecipe,
  suggestedBitrate,
  suggestions,
  versionChoices,
  videoDefaults,
  videoRecipe,
} from '../src/lib/mediavariants.ts';

const item = (over: Partial<MediaItem> = {}): MediaItem => ({
  id: 'm0',
  name: 'slate',
  kind: 'picture',
  format: 'png',
  size_bytes: 1000,
  width: 1920,
  height: 1080,
  created_ms: 0,
  path: '/m/m0.png',
  thumbnail_url: '/api/v1/media/m0/thumbnail',
  used_by: [],
  used_by_variants: 0,
  variants: [],
  status: 'ready',
  ...over,
});
const jpeg720: Recipe = { kind: 'picture', format: 'jpeg', width: 1280, height: 720, fit: 'contain' };

test('recipes read as one line', () => {
  assert.equal(recipeSummary(jpeg720), 'JPEG · 1280×720');
  assert.equal(recipeSummary({ kind: 'picture', format: 'png', fit: 'contain' }), 'PNG · original size');
  assert.equal(recipeSummary({ ...jpeg720, fit: 'cover', quality: 80 }), 'JPEG · 1280×720 · cropped to fill · quality 80');
  assert.equal(recipeSummary({ kind: 'video', video: 'h264', audio: 'aac', height: 720, video_bitrate_kbps: 3000 }), 'H.264 + AAC · 720p · 3 Mbit/s');
  assert.equal(recipeSummary({ kind: 'video', video: 'hevc', audio: 'none', width: 640, height: 360, fps: 25, video_bitrate_kbps: 800 }), 'H.265, no audio · 640×360 · 25 fps · 800 kbit/s');
  assert.equal(recipeSummary({ kind: 'video', video: 'copy', audio: 'aac' }), 'Original video + AAC');
  assert.equal(kbpsText(2500), '2.5 Mbit/s');
});

test('same recipes are found, ignoring what does not matter', () => {
  assert.ok(sameRecipe(jpeg720, { ...jpeg720 }));
  assert.ok(sameRecipe({ kind: 'picture', format: 'png', fit: 'contain' }, { kind: 'picture', format: 'png', fit: 'cover' }));
  assert.ok(!sameRecipe(jpeg720, { ...jpeg720, fit: 'cover' }));
});

test('the picture form makes a recipe or says what is wrong', () => {
  const f = pictureDefaults(item());
  assert.deepEqual(pictureRecipe(f, item()), { recipe: { kind: 'picture', format: 'jpeg', fit: 'contain' } });
  assert.deepEqual(pictureRecipe({ ...f, size: '720' }), { recipe: jpeg720 });
  assert.ok('problem' in pictureRecipe({ ...f, format: 'png' }, item()), 'a copy of the original is refused');
  assert.ok('problem' in pictureRecipe({ ...f, size: 'custom' }));
  assert.ok('problem' in pictureRecipe({ ...f, size: 'custom', width: '5' }));
  assert.deepEqual(pictureRecipe({ ...f, size: 'custom', width: '800', quality: '70' }), { recipe: { kind: 'picture', format: 'jpeg', width: 800, fit: 'contain', quality: 70 } });
  assert.ok('problem' in pictureRecipe({ ...f, quality: '0' }));
});

test('the video form sets the height only for a preset, and ignores size for a copy', () => {
  const f = { ...videoDefaults(), size: '720' as const, bitrate: '3000' };
  assert.deepEqual(videoRecipe(f), { recipe: { kind: 'video', video: 'h264', audio: 'aac', height: 720, video_bitrate_kbps: 3000 } });
  assert.deepEqual(videoRecipe({ ...f, video: 'copy', audio: 'aac' }), { recipe: { kind: 'video', video: 'copy', audio: 'aac' } });
  assert.ok('problem' in videoRecipe({ ...f, video: 'copy', audio: 'copy' }));
  assert.ok('problem' in videoRecipe({ ...f, bitrate: '5' }));
  assert.deepEqual(videoRecipe({ ...f, size: 'original', bitrate: '', fps: '30', audio: 'none' }), { recipe: { kind: 'video', video: 'h264', audio: 'none', fps: 30 } });
});

test('a custom video size must be even', () => {
  const f = { ...videoDefaults(), size: 'custom' as const, width: '1281', height: '720' };
  assert.ok('problem' in videoRecipe(f));
  assert.deepEqual(videoRecipe({ ...f, width: '1280' }), { recipe: { kind: 'video', video: 'h264', audio: 'aac', width: 1280, height: 720 } });
});

test('the bit rate follows the size', () => {
  assert.equal(suggestedBitrate(1080), 5000);
  assert.equal(suggestedBitrate(720), 3000);
  assert.equal(suggestedBitrate(576), 1800);
  assert.equal(suggestedBitrate(720, 'hevc'), 1800);
  assert.equal(suggestedBitrate(undefined), 3000);
});

test('suggestions skip what is bigger than the file and what already exists', () => {
  assert.deepEqual(suggestions(item(), []).map((s) => s.label), ['JPEG', 'JPEG 720p', 'Video loop 10 s (H.264 1080p)']);
  const made = [item({ id: 'v', parent: 'm0', recipe: jpeg720 })];
  assert.deepEqual(suggestions(item(), made).map((s) => s.label), ['JPEG', 'Video loop 10 s (H.264 1080p)']);
  assert.deepEqual(suggestions(item({ format: 'jpeg', height: 600 }), []).map((s) => s.label), ['Video loop 10 s (H.264 1080p)']);
  const video = item({ kind: 'video', format: 'ts', height: 1080 });
  assert.deepEqual(suggestions(video, []).map((s) => s.label), ['Still frame (JPEG)', 'H.264 + AAC for transcoding', 'H.264 + AAC 720p', 'H.264 + AAC 576p']);
});

test('pickers offer the original and the ready variants, and name the one in use', () => {
  const root = item();
  const ready = item({ id: 'v1', parent: 'm0', path: '/m/v1.jpg', format: 'jpeg', recipe: jpeg720, status: 'ready', created_ms: 2 });
  const busy = item({ id: 'v2', parent: 'm0', path: '/m/v2.jpg', recipe: { ...jpeg720, quality: 50 }, status: 'processing', created_ms: 3 });
  const items = [root, ready, busy];
  assert.deepEqual(versionChoices(items, '/m/m0.png').map((c) => c.label), ['Original', 'JPEG · 1280×720']);
  assert.deepEqual(versionChoices(items, '/m/v1.jpg').map((c) => c.item.id), ['m0', 'v1']);
  assert.deepEqual(versionChoices([root, busy], '/m/m0.png'), []);
  assert.equal(displayName(items, '/m/m0.png'), 'slate');
  assert.equal(displayName(items, '/m/v1.jpg'), 'slate · JPEG · 1280×720');
  assert.equal(displayName(items, '/nope'), undefined);
  assert.equal(variantNote(variantsOf(items, 'm0')), '2 variants, 1 processing');
  assert.equal(progressText({ progress: 0.456 }), 'Processing 46%');
});

test('an original counts the use of its variants', () => {
  const root = item({ used_by: [{ stream: 'a', input: 'x' }] });
  const v = item({ id: 'v1', parent: 'm0', recipe: jpeg720, used_by: [{ stream: 'b', input: 'backup.fallback' }, { stream: 'a', input: 'x' }] });
  assert.equal(familyUse(root, [v]).length, 3);
  assert.equal(withFamilyUse(root, [v]).used_by.length, 2);
  assert.equal(familyUse(root, [v])[1].via, 'JPEG · 1280×720');
});

const loop: Recipe = { kind: 'picture_to_video', video: 'h264', duration_s: 10, width: 1920, height: 1080, fit: 'contain', audio: 'silence' };
const frameJpeg: Recipe = { kind: 'video_to_picture', at_s: 5, format: 'jpeg', fit: 'contain' };

test('conversions read as one line, from what they were made of', () => {
  assert.equal(recipeSummary(loop), 'Video 10 s · H.264 1080p from picture');
  assert.equal(recipeSummary({ kind: 'picture_to_video', video: 'hevc', duration_s: 30, fps: 30, audio: 'none' }), 'Video 30 s · H.265 · 30 fps · no audio from picture');
  assert.equal(recipeSummary(frameJpeg), 'Picture · JPEG · frame at 5 s from video');
  assert.equal(recipeSummary({ kind: 'video_to_picture', format: 'png', width: 640, height: 360 }), 'Picture · PNG 640×360 · first frame from video');
  // The server's defaults do not make a different recipe.
  assert.ok(sameRecipe(loop, { ...loop, fps: 25 }));
  assert.ok(!sameRecipe(loop, { ...loop, duration_s: 20 }));
  assert.ok(sameRecipe({ kind: 'video_to_picture', format: 'png' }, { kind: 'video_to_picture', format: 'png', at_s: 0, fit: 'cover' }));
});

test('the conversion forms make a recipe or say what is wrong', () => {
  assert.deepEqual(clipRecipe(clipDefaults()), { recipe: { kind: 'picture_to_video', video: 'h264', duration_s: 10, width: 1920, height: 1080, fit: 'contain', audio: 'silence' } });
  assert.ok('problem' in clipRecipe({ ...clipDefaults(), duration: '0' }));
  assert.ok('problem' in clipRecipe({ ...clipDefaults(), duration: '3601' }));
  assert.ok('problem' in clipRecipe({ ...clipDefaults(), size: 'custom', width: '1281' }));
  assert.ok('problem' in clipRecipe({ ...clipDefaults(), fps: '200' }));
  assert.ok('problem' in clipRecipe({ ...clipDefaults(), bitrate: '50' }));
  const custom = clipRecipe({ ...clipDefaults(), size: 'original', fps: '30', bitrate: '1500', audio: 'none', video: 'hevc' });
  assert.deepEqual(custom, { recipe: { kind: 'picture_to_video', video: 'hevc', duration_s: 10, fit: 'contain', audio: 'none', fps: 30, video_bitrate_kbps: 1500 } });
  assert.deepEqual(frameRecipe(frameDefaults()), { recipe: { kind: 'video_to_picture', at_s: 0, format: 'jpeg', fit: 'contain' } });
  assert.deepEqual(frameRecipe({ ...frameDefaults(), at: '2,5', format: 'png' }), { recipe: { kind: 'video_to_picture', at_s: 2.5, format: 'png', fit: 'contain' } });
  assert.ok('problem' in frameRecipe({ ...frameDefaults(), at: 'soon' }));
  assert.ok('recipe' in frameRecipe({ ...frameDefaults(), format: 'png', quality: '80' }));
  assert.ok('problem' in frameRecipe({ ...frameDefaults(), quality: '101' }));
});

test('one-click suggestions of a conversion ask first, in words', () => {
  const picture = item({ name: 'slate.png' });
  const clipIdea = suggestions(picture, []).find((s) => s.key === 'clip');
  assert.ok(clipIdea);
  assert.equal(confirmQuestion('slate.png', clipIdea.recipe), 'Make a 10 s H.264 1080p video with silent audio from slate.png?');
  assert.match(confirmDetail(clipIdea.recipe), /background/);
  assert.equal(confirmQuestion('slate.png', { kind: 'picture', format: 'jpeg', width: 1920, height: 1080 }), 'Make a JPEG 1920×1080 of slate.png?');
  const video = item({ kind: 'video', format: 'ts', name: 'clip.ts', duration_s: 60 });
  const frameIdea = suggestions(video, []).find((s) => s.key === 'frame');
  assert.equal(frameIdea?.label, 'Still frame (JPEG)');
  assert.equal(confirmQuestion('clip.ts', frameIdea!.recipe), 'Make a JPEG still frame at 1 s of clip.ts?');
  // Once made it is not offered again.
  const made = [item({ id: 'v', parent: 'm0', kind: 'video', recipe: loop })];
  assert.ok(!suggestions(picture, made).some((s) => s.key === 'clip'));
});

test('a video made of a picture is a version where a video is wanted, not where a picture is', () => {
  const root = item();
  const jpeg = item({ id: 'v1', parent: 'm0', path: '/m/v1.jpg', format: 'jpeg', recipe: jpeg720, created_ms: 2 });
  const clip1 = item({ id: 'c1', parent: 'm0', kind: 'video', format: 'ts', path: '/m/c1.ts', recipe: loop, created_ms: 3 });
  const clip2 = item({ id: 'c2', parent: 'm0', kind: 'video', format: 'ts', path: '/m/c2.ts', recipe: { ...loop, duration_s: 30 }, created_ms: 4 });
  const items = [root, jpeg, clip1, clip2];
  assert.deepEqual(versionChoices(items, '/m/m0.png').map((c) => c.item.id), ['m0', 'v1']);
  assert.deepEqual(versionChoices(items, '/m/c1.ts').map((c) => c.item.id), ['c1', 'c2']);
  // A single video version leaves nothing to choose (the picker draws nothing for one).
  assert.equal(versionChoices([root, clip1], '/m/c1.ts').length, 1);
});
