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
