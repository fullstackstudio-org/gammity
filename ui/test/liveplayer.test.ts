// The live player of the stream Overview: the address it plays, the audio choices and the
// address of one choice. Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { MediaTrack } from '../src/lib/api-types.ts';
import type { StreamMedia } from '../src/lib/api-types.ts';
import {
  audioChoices,
  audioOptions,
  codecBlock,
  codecSupport,
  levelText,
  latencyText,
  outputCodecs,
  outputPlayable,
  playSources,
  protection,
  startAudio,
  trackName,
  videoOnly,
  withAudio,
} from '../src/lib/liveplayer.ts';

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

// A Chrome-like browser: H.264, HEVC, AAC, MPEG audio and Opus, no AC-3.
const chrome = codecSupport((t) => !/ac-3|ec-3/.test(t));

const mpeg2Media: StreamMedia = {
  stream: 'test',
  running: true,
  input: {
    tracks: [
      { id: 'v1', kind: 'video', codec: 'h264', pid: 256, bitrate_bps: 140_000 },
      { id: 'a1', kind: 'audio', codec: 'mp2', pid: 257, bitrate_bps: 126_000 },
    ],
  } as StreamMedia['input'],
  output: {
    tracks: [
      { id: 'v1', kind: 'video', codec: 'mpeg2video', pid: 256, bitrate_bps: 295_000 },
      { id: 'a1', kind: 'audio', codec: 'mp2', pid: 257, bitrate_bps: 72_000 },
    ],
    renditions: [{ id: 'mpeg2', primary: true, bitrate_bps: 400_000, video: { id: 'v1', kind: 'video', codec: 'mpeg2video', pid: 256, bitrate_bps: 295_000 } }],
  },
};

test('codec support follows Media Source, MPEG-2 video never plays', () => {
  assert.equal(chrome('h264'), true);
  assert.equal(chrome('mp2'), true);
  assert.equal(chrome('ac3'), false);
  assert.equal(chrome('mpeg2video'), false);
  assert.equal(chrome('dts'), false);
  // Without Media Source (native HLS): the codecs Safari plays.
  const native = codecSupport(null);
  assert.equal(native('h264'), true);
  assert.equal(native('mpeg2video'), false);
});

test('the codecs of an output follow the rendition it sends', () => {
  const infos = [
    { id: 'ts', kind: 'http_ts' },
    { id: 'src', kind: 'http_ts', rendition: 'source' },
  ];
  assert.deepEqual(outputCodecs('ts', infos, mpeg2Media), { video: ['mpeg2video'], audio: ['mp2'] });
  assert.deepEqual(outputCodecs('src', infos, mpeg2Media), { video: ['h264'], audio: ['mp2'] });
  assert.equal(outputCodecs('ts', infos, { ...mpeg2Media, running: false }), null);
  assert.equal(outputCodecs('ts', infos, null), null);
  // An HLS ladder plays when one of its renditions does.
  const ladder: StreamMedia = {
    ...mpeg2Media,
    output: {
      ...mpeg2Media.output,
      renditions: [
        ...(mpeg2Media.output.renditions ?? []),
        { id: 'sd', primary: false, bitrate_bps: 1, video: { id: 'v1', kind: 'video', codec: 'h264', pid: 256, bitrate_bps: 1 } },
      ],
    },
  };
  const hls = outputCodecs('hls', [{ id: 'hls', kind: 'hls' }], ladder);
  assert.deepEqual(hls, { video: ['mpeg2video', 'h264'], audio: ['mp2'] });
  assert.equal(outputPlayable(hls, chrome), true);
  assert.equal(outputPlayable({ video: [], audio: ['aac'] }, chrome), true);
  assert.equal(outputPlayable({ video: [], audio: ['ac3'] }, chrome), false);
  assert.equal(outputPlayable(null, chrome), true);
});

test('outputs with MPEG-2 video are not played, and the reason names the codec', () => {
  const urls = [
    { group: 'web' as const, protocol: 'HTTP-TS', output: '1', url: 'http://h:8000/play/test', enabled: true },
    { group: 'web' as const, protocol: 'HLS', output: '2', url: 'http://h:8000/hls/test/index.m3u8', enabled: true },
  ];
  const outputs = [{ id: '1' }, { id: '2' }];
  const infos = [
    { id: '1', kind: 'http_ts' },
    { id: '2', kind: 'hls' },
  ];
  const codecsOf = (id: string) => outputCodecs(id, infos, mpeg2Media);
  assert.deepEqual(playSources(urls, outputs, 'http://h:8000', codecsOf, chrome), []);
  assert.equal(codecBlock(urls, outputs, codecsOf, chrome), 'MPEG-2 video');
  // MP2 is named too where the browser cannot play it.
  const noMp2 = codecSupport((t) => t !== 'audio/mpeg');
  assert.equal(codecBlock(urls, outputs, codecsOf, noMp2), 'MPEG-2 video / MP2 audio');
  // The same stream with H.264 plays; unknown codecs (media info not there yet) are tried.
  const h264Media: StreamMedia = {
    ...mpeg2Media,
    output: { tracks: mpeg2Media.input.tracks ?? [], renditions: [] },
  };
  assert.equal(playSources(urls, outputs, 'http://h:8000', (id) => outputCodecs(id, infos, h264Media), chrome).length, 2);
  assert.equal(codecBlock(urls, outputs, (id) => outputCodecs(id, infos, h264Media), chrome), null);
  assert.equal(playSources(urls, outputs, 'http://h:8000', () => null, chrome).length, 2);
  // One H.264 output among MPEG-2 outputs: only that one plays, and nothing is blocked.
  const mixed = (id: string) => (id === '1' ? outputCodecs(id, [{ id: '1', kind: 'http_ts', rendition: 'source' }], mpeg2Media) : codecsOf(id));
  assert.deepEqual(playSources(urls, outputs, 'http://h:8000', mixed, chrome), [{ kind: 'ts', url: 'http://h:8000/play/test' }]);
  assert.equal(codecBlock(urls, outputs, mixed, chrome), null);
  // Without a codec check the list is as before.
  assert.equal(playSources(urls, outputs, 'http://h:8000').length, 2);
});

test('audio the browser cannot decode: another track, else the picture alone', () => {
  const ac3First: MediaTrack[] = [tracks[0], tracks[2], tracks[1]];
  assert.deepEqual(startAudio(ac3First, chrome), { audio: 'a1', silent: null });
  assert.deepEqual(startAudio(tracks, chrome), { audio: null, silent: null });
  const onlyAc3: MediaTrack[] = [tracks[0], tracks[2]];
  assert.deepEqual(startAudio(onlyAc3, chrome), { audio: null, silent: 'AC-3 audio' });
  assert.equal(videoOnly('/hls/x/index.m3u8?token=t', onlyAc3), '/hls/x/index.m3u8?token=t&tracks=v1');
  assert.equal(videoOnly('http://h:8000/play/x', onlyAc3), 'http://h:8000/play/x?tracks=v1');
});
