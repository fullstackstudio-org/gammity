// Transcode profiles in the dashboard (docs/transcoding-profiles.md): inheritance, overrides,
// reset, a profile change reaching its users, renditions merged by id, and the users of a profile
// (a profile in use cannot be deleted). Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { renditionsOf } from '../src/lib/transcode/inline.ts';
import {
  adoptProfile,
  effectiveRenditions,
  effectiveSettings,
  isOverridden,
  mergeVideo,
  overridePaths,
  overrideValue,
  profileFrom,
  profileUsers,
  resetSetting,
  setOverride,
  usesLine,
  userWords,
  valueWords,
} from '../src/lib/transcode/profile.ts';

const profile = () => ({
  id: 'hd',
  hw: 'none',
  gop_s: 4,
  audio: { codec: 'aac', bitrate_kbps: 128 },
  renditions: [
    { id: '1080p', video: { codec: 'h264', height: 1080, bitrate_kbps: 5000, preset: 'fast' } },
    { id: '720p', video: { codec: 'h264', width: 1280, height: 720, bitrate_kbps: 2800 } },
  ],
});

test('unset settings inherit, set settings override', () => {
  const entry = { profile: 'hd', gop_frames: 50, audio: { bitrate_kbps: 96 } };
  const e = effectiveSettings(entry, profile());
  assert.equal(e.hw, 'none');
  // gop_s and gop_frames are one setting: the user's pair wins.
  assert.equal(e.gop_s, undefined);
  assert.equal(e.gop_frames, 50);
  assert.deepEqual(e.audio, { codec: 'aac', bitrate_kbps: 96 });
  assert.equal(e.renditions.length, 2);
  assert.deepEqual(overridePaths(entry), ['gop_frames', 'audio.bitrate_kbps']);
  assert.ok(isOverridden(entry, 'gop_frames'));
  assert.ok(!isOverridden(entry, 'hw'));
});

test('a reset returns the profile value and a profile change reaches the user', () => {
  const entry: Record<string, unknown> = { profile: 'hd', gop_s: 1 };
  assert.equal(effectiveSettings(entry, profile()).gop_s, 1);
  resetSetting(entry, 'gop_s');
  assert.equal(effectiveSettings(entry, profile()).gop_s, 4);
  const changed = { ...profile(), gop_s: 2 };
  assert.equal(effectiveSettings(entry, changed).gop_s, 2);
  assert.deepEqual(overridePaths(entry), []);
});

test('renditions are overridden by id and an emptied override goes away', () => {
  const entry: Record<string, unknown> = { profile: 'hd' };
  setOverride(entry, '720p', 'video', 'bitrate_kbps', 2000);
  setOverride(entry, '720p', 'video', 'width', null);
  setOverride(entry, '720p', 'audio', 'bitrate_kbps', 64);
  const ladder = effectiveRenditions(entry, profile());
  assert.equal(ladder[0].video.bitrate_kbps, 5000);
  assert.equal(ladder[1].video.bitrate_kbps, 2000);
  assert.equal(ladder[1].video.width, undefined, 'null removes what the profile sets');
  assert.equal(ladder[1].video.height, 720);
  assert.equal(ladder[1].audio.bitrate_kbps, 64);
  assert.equal(overrideValue(entry, '720p', 'video', 'bitrate_kbps'), 2000);
  assert.deepEqual(overridePaths(entry), ['renditions[720p].video.bitrate_kbps', 'renditions[720p].video.width', 'renditions[720p].audio.bitrate_kbps']);
  // The stream tab shows the same ladder.
  assert.equal(renditionsOf(entry, [profile()])[1].video.bitrate_kbps, 2000);
  // Resetting every field removes the override.
  setOverride(entry, '720p', 'video', 'bitrate_kbps', undefined);
  setOverride(entry, '720p', 'video', 'width', undefined);
  setOverride(entry, '720p', 'audio', 'bitrate_kbps', undefined);
  assert.equal(entry.rendition_overrides, undefined);
  // A profile change of a field the user did not override comes through.
  setOverride(entry, '1080p', 'video', 'bitrate_kbps', 4500);
  const changed = profile();
  changed.renditions[0].video.height = 1088;
  const r = effectiveRenditions(entry, changed)[0];
  assert.equal(r.video.bitrate_kbps, 4500);
  assert.equal(r.video.height, 1088);
});

test('own renditions replace the profile ladder', () => {
  const entry = { profile: 'hd', renditions: [{ id: 'only', video: 'copy' }] };
  assert.deepEqual(
    effectiveRenditions(entry, profile()).map((r) => r.id),
    ['only'],
  );
});

test('a codec change drops the settings of the other encoder', () => {
  const v = mergeVideo({ codec: 'h264', bitrate_kbps: 5000, preset: 'fast', profile: 'high' }, { codec: 'hevc' }) as Record<string, unknown>;
  assert.deepEqual(v, { codec: 'hevc', bitrate_kbps: 5000 });
  assert.equal(mergeVideo({ codec: 'h264' }, 'copy'), 'copy');
});

test('the users of a profile, so one in use cannot be deleted', () => {
  const config = {
    streams: [
      { id: 'tv', transcode: { profile: 'hd', gop_s: 2 }, inputs: [] },
      { id: 'cam', inputs: [{ type: 'capture', id: 'usb', profile: 'hd' }] },
      { id: 'other', transcode: { profile: 'sd' }, inputs: [] },
    ],
    transcoders: [{ id: 't', source: 'tv', profile: 'hd' }],
  };
  const users = profileUsers(config, 'hd');
  assert.deepEqual(users.map(userWords), ['stream tv', 'stream cam (input usb)', 'transcoder t']);
  assert.equal(users[0].overrides, 1);
  assert.deepEqual(profileUsers(config, 'none'), []);
});

test('adopting a profile drops the filled-in defaults the profile sets', () => {
  const entry: Record<string, unknown> = { gop_s: 2, deinterlace: 'auto', hw: 'nvenc' };
  adoptProfile(entry, profile(), { gop_s: 2, deinterlace: 'auto', hw: 'auto' });
  // gop_s was the default and the profile sets it; deinterlace is not in the profile; hw differs from the default.
  assert.deepEqual(entry, { deinterlace: 'auto', hw: 'nvenc' });
});

test('a new profile from a stream keeps only transcode settings', () => {
  const p = profileFrom({ enabled: false, record: 'source', profile: 'x', hw: 'nvenc', renditions: [{ id: 'a', video: 'copy' }] }, 'mine', 'Mine');
  assert.deepEqual(p, { id: 'mine', description: 'Mine', hw: 'nvenc', renditions: [{ id: 'a', video: 'copy' }] });
});

test('words for the profile line and inherited values', () => {
  assert.equal(usesLine('hd', 2), 'Uses profile hd · 2 overrides');
  assert.equal(usesLine('hd', 1), 'Uses profile hd · 1 override');
  assert.equal(usesLine('hd', 0), 'Uses profile hd · no overrides');
  assert.equal(valueWords(4000, 'kbps'), '4 Mbit/s');
  assert.equal(valueWords(800, 'kbps'), '800 kbit/s');
  assert.equal(valueWords(2, 's'), '2 s');
  assert.equal(valueWords(true), 'on');
});
