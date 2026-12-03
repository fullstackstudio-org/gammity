import assert from 'node:assert/strict';
import { test } from 'node:test';
import { defaultSection } from '../src/lib/transcode/inline.ts';
import { applySize, audioOutput, autoId, rateText, sizeKey, videoOutput } from '../src/lib/transcode/track.ts';

test('rates are written in the unit that reads best', () => {
  assert.equal(rateText(2800), '2.8 Mbit/s');
  assert.equal(rateText(128), '128 kbit/s');
  assert.equal(rateText(undefined), '');
});

test('a video track is one line, or nothing when it is copied', () => {
  assert.equal(videoOutput({ id: 'x', video: 'copy' }), null);
  assert.equal(videoOutput({ id: 'x', video: { codec: 'hevc', width: 1280, height: 720, bitrate_kbps: 4000 } }), 'H.265 · 1280×720 · 4 Mbit/s');
  assert.equal(videoOutput({ id: 'x', video: { codec: 'h264', height: 1080 } }), 'H.264 · 1080p');
});

test('an audio track says its channels and bit rate', () => {
  assert.equal(audioOutput({ codec: 'aac', channels: 2, bitrate_kbps: 128 }), 'AAC · stereo · 128 kbit/s');
  assert.equal(audioOutput({ codec: 'copy' }), null);
  assert.equal(audioOutput(undefined, { codec: 'ac3' }), 'AC-3 · 128 kbit/s');
});

test('picture size presets map to a width and a height and back', () => {
  const v: Record<string, unknown> = { codec: 'h264' };
  assert.equal(sizeKey(v), 'source');
  applySize(v, '720p');
  assert.deepEqual([v.width, v.height, sizeKey(v)], [1280, 720, '720p']);
  assert.equal(autoId(v), '720p');
  v.width = 1000;
  assert.equal(sizeKey(v), 'custom');
  applySize(v, 'source');
  assert.equal(sizeKey(v), 'source');
  assert.equal(autoId(v), 'h264');
  assert.equal(autoId('copy'), 'copy');
});

test('a plain switch-on encodes the video and copies the audio', () => {
  const s = defaultSection() as { renditions: { id: string; video: { bitrate_kbps: number } }[]; audio: { codec: string } };
  assert.equal(s.renditions[0].video.bitrate_kbps, 4000);
  assert.equal(s.audio.codec, 'copy');
  assert.ok(!['source', 'transcode', 'all'].includes(s.renditions[0].id));
  assert.equal((defaultSection(6800) as typeof s).renditions[0].video.bitrate_kbps, 6800);
});

test('switching the codec drops the profile, level and options of the old one', async () => {
  const { retargetCodec } = await import('../src/lib/transcode/track.ts');
  const v: Record<string, unknown> = { codec: 'h264', profile: 'high', level: '4.1', preset: 'slow', b_frames: 2, refs: 3, bitrate_kbps: 3500, encoder_options: { tune: 'film' }, extra_args: ['-x'] };
  retargetCodec(v, 'mpeg2');
  assert.equal(v.codec, 'mpeg2');
  assert.equal(v.profile, undefined);
  assert.equal(v.level, undefined);
  assert.equal(v.refs, undefined);
  assert.equal(v.encoder_options, undefined);
  assert.equal(v.extra_args, undefined);
  assert.equal(v.preset, 'slow');
  assert.equal(v.bitrate_kbps, 3500);
  const w: Record<string, unknown> = { codec: 'h264', profile: 'main', bitrate_kbps: 1000 };
  retargetCodec(w, 'hevc');
  assert.equal(w.profile, 'main');
  const a: Record<string, unknown> = { codec: 'h264', profile: 'high', preset: 'p4', b_frames: 2, interlace: 'tff' };
  retargetCodec(a, 'av1');
  assert.deepEqual([a.profile, a.b_frames, a.interlace, a.preset], [undefined, undefined, undefined, 'p4']);
});

test('MPEG-2 has no constant quality: crf becomes vbr with a bit rate', async () => {
  const { retargetCodec } = await import('../src/lib/transcode/track.ts');
  const v: Record<string, unknown> = { codec: 'h264', rc: 'crf', crf: 23, height: 720 };
  retargetCodec(v, 'mpeg2');
  assert.deepEqual([v.rc, v.crf, v.bitrate_kbps], ['vbr', undefined, 3500]);
});

test('the bit rate is required for vbr and cbr, prefilled by picture size, and absent for crf', async () => {
  const { ensureRate, rateRequired, defaultRateKbps } = await import('../src/lib/transcode/track.ts');
  assert.deepEqual([1080, 720, 576, 480].map((h) => defaultRateKbps(h)), [6000, 3500, 2500, 1500]);
  assert.equal(defaultRateKbps(undefined, 4200), 4200);
  assert.equal(rateRequired({ codec: 'h264', rc: 'vbr' }), true);
  assert.equal(rateRequired({ codec: 'h264', rc: 'cbr' }), true);
  assert.equal(rateRequired({ codec: 'h264', rc: 'crf', crf: 23 }), false);
  assert.equal(rateRequired({ codec: 'h264', bitrate_kbps: 2000 }), true);
  const v: Record<string, unknown> = { codec: 'h264', rc: 'vbr', height: 1080 };
  ensureRate(v);
  assert.equal(v.bitrate_kbps, 6000);
  const c: Record<string, unknown> = { codec: 'h264', rc: 'crf', crf: 23, bitrate_kbps: 2000 };
  ensureRate(c);
  assert.equal(c.bitrate_kbps, undefined);
});
