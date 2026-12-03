// The live player of the stream Overview: the address it plays, the audio choices and the
// address of one choice. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaTrack } from '../src/lib/api-types.ts';
import { audioChoices, audioOptions, levelText, latencyText, playSources, protection, trackName, withAudio } from '../src/lib/liveplayer.ts';

const tracks: MediaTrack[] = [
  { id: 'v1', kind: 'video', codec: 'h264', pid: 256, bitrate_bps: 4_000_000, width: 1280, height: 720 },
  { id: 'a1', kind: 'audio', codec: 'mp2', pid: 257, bitrate_bps: 192_000, language: 'dut', channels: 2 },
  { id: 'a2', kind: 'audio', codec: 'ac3', pid: 258, bitrate_bps: 384_000, language: 'eng', channels: 6 },
  { id: 'l1', kind: 'subtitle', codec: 'subtitle', pid: 259, bitrate_bps: 10_000, language: 'dut' },
];

test('the player tries HLS, then HTTP-TS, on this origin first, never a protected output', () => {
  const urls = [
    { group: 'web' as const, protocol: 'HTTP-TS', output: 'ts', url: 'http://h:8000/play/x', enabled: true },
    { group: 'web' as const, protocol: 'HLS', output: 'hls', url: 'http://h:8000/hls/x/index.m3u8', enabled: true },
    { group: 'web' as const, protocol: 'HLS', output: 'enc', url: 'http://h:8000/hls/enc/index.m3u8', enabled: true },
    { group: 'web' as const, protocol: 'JPEG', output: 'thumb', url: 'http://h:8000/preview/x.jpg', enabled: true },
  ];
  const outputs = [{ id: 'ts' }, { id: 'hls' }, { id: 'enc', encryption: { key: 'k' } }, { id: 'thumb' }];
  assert.deepEqual(playSources(urls, outputs, 'http://localhost:5173'), [
    { kind: 'hls', url: 'http://localhost:5173/hls/x/index.m3u8' },
    { kind: 'hls', url: 'http://h:8000/hls/x/index.m3u8' },
    { kind: 'ts', url: 'http://localhost:5173/play/x' },
    { kind: 'ts', url: 'http://h:8000/play/x' },
  ]);
  // On the play listener itself there is one address per output.
  assert.equal(playSources(urls, outputs, 'http://h:8000').length, 2);
  assert.deepEqual(playSources([{ ...urls[1], enabled: false }], outputs, 'http://h:8000'), []);
});

test('a scrambled stream, or one whose only outputs carry DRM, is protected', () => {
  assert.equal(protection({ scramble: { type: 'biss' }, outputs: [] }, []), 'drm');
  assert.equal(protection({ outputs: [{ id: 'hls', drm: { provider: 'p' } }] }, []), 'drm');
  assert.equal(protection({ outputs: [{ id: 'hls', drm: { provider: 'p' } }, { id: 'ts' }] }, [{ kind: 'ts', url: '/play/x' }]), null);
  assert.equal(protection({ outputs: [{ id: 'ts' }] }, []), null);
});

test('audio choices name the language, codec and channels', () => {
  assert.deepEqual(audioChoices(tracks), [
    { id: 'a1', label: 'a1 · dut · mp2 stereo' },
    { id: 'a2', label: 'a2 · eng · ac3 5.1' },
  ]);
});

test('one audio track is chosen with the track selection of the play request', () => {
  assert.equal(withAudio('http://h:8000/hls/x/index.m3u8', tracks, 'a2'), 'http://h:8000/hls/x/index.m3u8?tracks=v1a2');
  assert.equal(withAudio('/hls/x/index.m3u8?token=t', tracks, 'a1'), '/hls/x/index.m3u8?token=t&tracks=v1a1');
  assert.equal(withAudio('/hls/x/index.m3u8', tracks, null), '/hls/x/index.m3u8');
});

test('latency reads in seconds, then minutes', () => {
  assert.equal(latencyText(4.4), '4 s');
  assert.equal(latencyText(65), '1 min 5 s');
});

test('audio menu names tracks by language and tells equal languages apart', () => {
  assert.deepEqual(audioOptions(tracks), [
    { id: 'a1', label: 'Dutch' },
    { id: 'a2', label: 'English' },
  ]);
  const twice = [
    { id: 'a1', kind: 'audio', codec: 'mp2', language: 'eng', channels: 2 },
    { id: 'a2', kind: 'audio', codec: 'ac3', language: 'eng', channels: 6 },
  ] as unknown as Parameters<typeof audioOptions>[0];
  assert.deepEqual(audioOptions(twice).map((o) => o.label), ['English · mp2 stereo', 'English · ac3 5.1']);
});

test('player tracks and levels get readable names', () => {
  assert.equal(trackName({ lang: 'nl', name: 'x' }, 'Audio 1'), 'Dutch');
  assert.equal(trackName({ name: 'Commentary' }, 'Audio 1'), 'Commentary');
  assert.equal(trackName({}, 'Audio 3'), 'Audio 3');
  assert.equal(levelText({ height: 720 }), '720p');
  assert.equal(levelText({ bitrate: 2_400_000 }), '2.4 Mbit/s');
});
