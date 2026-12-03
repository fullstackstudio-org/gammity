// The words of the media info panels: track lines, channel names, the quality class of the
// header and the selectors an operator copies. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaTrack } from '../src/lib/api-types.ts';
import {
  channelName,
  codecName,
  depthWords,
  firstVideo,
  fpsText,
  kbit,
  kbitFigure,
  formatText,
  languageName,
  trackWord,
  qualityClass,
  renditionLine,
  scanText,
  srtStreamId,
  trackFacts,
  trackLine,
  trackSelector,
} from '../src/lib/mediainfo.ts';

const track = (t: Partial<MediaTrack> & Pick<MediaTrack, 'id' | 'kind' | 'codec' | 'pid'>): MediaTrack => ({ bitrate_bps: 0, ...t });

const video = track({ id: 'v1', kind: 'video', codec: 'mpeg2video', pid: 2671, bitrate_bps: 3_900_000, width: 1024, height: 576, fps: 25, progressive: false });
const audio = track({ id: 'a1', kind: 'audio', codec: 'ac3', pid: 2672, bitrate_bps: 128_000, language: 'fra', channels: 2, sample_rate: 48000 });
const sub = track({ id: 'l1', kind: 'subtitle', codec: 'subtitle', pid: 2677, language: 'fra' });

test('video, audio and subtitle lines name what is known, in reading order', () => {
  assert.deepEqual(trackFacts(video), ['mpeg2 video', '1024x576', '25 fps', 'interlaced']);
  assert.deepEqual(trackFacts(audio), ['ac3', 'stereo', '48 kHz', 'fra']);
  assert.deepEqual(trackFacts(sub), ['subtitle', 'fra']);
  assert.equal(trackLine(video), 'v1 mpeg2 video 1024x576 25 fps interlaced, 3,900 kbit/s, pid 2671');
  assert.equal(trackLine(audio), 'a1 ac3 stereo 48 kHz fra, 128 kbit/s, pid 2672');
  // Nothing known beyond the codec: no empty words, no bit rate of zero.
  assert.equal(trackLine(track({ id: 'v1', kind: 'video', codec: 'h264', pid: 256 })), 'v1 h264, pid 256');
});

test('an output track says which PID it had at the input', () => {
  const t = track({ id: 'a1', kind: 'audio', codec: 'aac', pid: 600, source_pid: 257 });
  assert.equal(trackLine(t), 'a1 aac, pid 600 (was 257)');
});

test('codec and channel names', () => {
  assert.equal(codecName('mpeg2video'), 'mpeg2 video');
  assert.equal(codecName('hevc'), 'hevc');
  assert.equal(codecName('eac3'), 'eac3');
  assert.equal(codecName('unheard'), 'unheard');
  assert.equal(channelName(1), 'mono');
  assert.equal(channelName(2), 'stereo');
  assert.equal(channelName(6), '5.1');
  assert.equal(channelName(8), '7.1');
  assert.equal(channelName(3), '3 ch');
});

test('frame rates keep two decimals only where there are some', () => {
  assert.equal(fpsText(25), '25');
  assert.equal(fpsText(29.97), '29.97');
  assert.equal(fpsText(59.940059), '59.94');
  assert.equal(scanText(true), 'progressive');
  assert.equal(scanText(false), 'interlaced');
  assert.equal(scanText(undefined), null);
  assert.equal(kbit(4_057_000), '4,057 kbit/s');
  assert.equal(kbit(499), '0 kbit/s');
});

test('the quality class follows the height of the output picture', () => {
  assert.equal(qualityClass(720, 576), 'SD');
  assert.equal(qualityClass(1024, 576), 'SD');
  assert.equal(qualityClass(1280, 720), 'HD');
  assert.equal(qualityClass(1440, 1080), 'FHD');
  assert.equal(qualityClass(1920, 1080), 'FHD');
  assert.equal(qualityClass(3840, 2160), 'UHD');
  // A cropped film picture is still the class of its width.
  assert.equal(qualityClass(1920, 800), 'FHD');
  assert.equal(qualityClass(1280, 536), 'HD');
  assert.equal(qualityClass(undefined, undefined), null);
  assert.equal(qualityClass(1920, 0), null);
});

test('the first video track of a side', () => {
  assert.equal(firstVideo([audio, video, sub])?.id, 'v1');
  assert.equal(firstVideo([audio, sub]), undefined);
});

test('selectors to copy', () => {
  assert.equal(trackSelector(audio), '?tracks=a1');
  assert.equal(srtStreamId('news', track({ id: 'a2', kind: 'audio', codec: 'aac', pid: 1 })), '#!::r=news,tracks=a2');
});

test('a rendition line is its id, size and bit rate', () => {
  const sd = track({ id: 'v1', kind: 'video', codec: 'h264', pid: 256, width: 640, height: 360, bitrate_bps: 800_000 });
  assert.equal(renditionLine({ id: 'sd', primary: false, bitrate_bps: 900_000, video: sd }), 'sd 640x360 800 kbit/s');
  // Without a video track: the bit rate of the whole rendition; without anything: the id.
  assert.equal(renditionLine({ id: 'ld', primary: false, bitrate_bps: 400_000 }), 'ld 400 kbit/s');
  assert.equal(renditionLine({ id: 'ld', primary: false, bitrate_bps: 0 }), 'ld');
});

test('the depth of an archive in words', () => {
  assert.equal(depthWords(30 * 86400), '1 month');
  assert.equal(depthWords(65 * 86400), '2 months');
  assert.equal(depthWords(86400), '1 day');
  assert.equal(depthWords(3 * 86400 + 5), '3 days');
  assert.equal(depthWords(2 * 3600), '2 hours');
  assert.equal(depthWords(1800), '30 min');
  assert.equal(depthWords(-5), '0 min');
});

test('data PIDs: private data and the EIT, not the other tables', async () => {
  const { dataPids } = await import('../src/lib/mediainfo.ts');
  const pids = [
    { pid: 0, kind: 'psi' as const, label: 'PAT', bitrate_bps: 1000 },
    { pid: 17, kind: 'psi' as const, label: 'SDT/BAT', bitrate_bps: 1000 },
    { pid: 18, kind: 'psi' as const, label: 'EIT', bitrate_bps: 20_000 },
    { pid: 500, kind: 'data' as const, label: 'SCTE-35', bitrate_bps: 300 },
    { pid: 8191, kind: 'null' as const, label: 'Null', bitrate_bps: 1 },
  ];
  assert.deepEqual(dataPids(pids), [
    { pid: 18, name: 'EIT', bitrate_bps: 20_000 },
    { pid: 500, name: 'SCTE-35', bitrate_bps: 300 },
  ]);
});

test('table words: format, language, bit rate figure', () => {
  assert.equal(formatText(video), '1024×576 · 25i');
  assert.equal(formatText(track({ id: 'v1', kind: 'video', codec: 'h264', pid: 1, width: 1280, height: 720, fps: 25, progressive: true })), '1280×720 · 25p');
  assert.equal(formatText(track({ id: 'v1', kind: 'video', codec: 'h264', pid: 1, fps: 29.97 })), '29.97 fps');
  assert.equal(formatText(audio), 'Stereo · 48 kHz');
  assert.equal(formatText(sub), '');
  assert.equal(languageName('deu'), 'German (deu)');
  assert.equal(languageName('ger'), 'German (ger)');
  assert.equal(languageName(null), '');
  assert.equal(kbitFigure(3_948_000), '3,948');
});

test('a track is numbered within its side only where the kind repeats', () => {
  const a1 = track({ id: 'a1', kind: 'audio', codec: 'mp2', pid: 1 });
  const a2 = track({ id: 'a2', kind: 'audio', codec: 'mp2', pid: 2 });
  assert.equal(trackWord(video, [video, a1, a2]), 'Video');
  assert.equal(trackWord(a2, [video, a1, a2]), 'Audio 2');
  assert.equal(trackWord(a1, [a1]), 'Audio');
});
