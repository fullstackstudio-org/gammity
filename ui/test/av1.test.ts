// AV1 in the transcoding forms: which nodes offer it, where it is encoded, the ladder it makes.
// Run with `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { codecChoice, softwareChoice } from '../src/lib/transcode/caps.ts';
import { buildLadders, renditionOf } from '../src/lib/transcode/ladder.ts';

const enc = (name: string) => ({ name, kind: 'video', description: '' });
const t = (device: string, family: string, codec: string, encoder: string, ok: boolean) => ({ device, family, codec, encoder, ok, error: ok ? null : 'failed', took_ms: 1 });

function caps(encoders: string[], tests: ReturnType<typeof t>[] = []) {
  return {
    ffmpeg: { path: 'ffmpeg', version: '8.0.1', error: null },
    encoders: encoders.map(enc),
    decoders: [],
    filters: [],
    hwaccels: [],
    devices: [],
    tests,
    device_tests: [],
    av1_ts: { status: 'supported', encoder: 'libsvtav1', detail: null },
  } as never;
}

test('software AV1 takes libsvtav1 and falls back to libaom-av1', () => {
  assert.deepEqual(softwareChoice(caps(['libsvtav1']), 'av1'), { ok: true });
  const aom = softwareChoice(caps(['libaom-av1']), 'av1');
  assert.equal(aom.ok, true);
  assert.match(aom.note ?? '', /libaom-av1/);
  // libsvtav1 whose test failed: libaom-av1 is used.
  const failed = softwareChoice(caps(['libsvtav1', 'libaom-av1'], [t('cpu', 'software', 'av1', 'libsvtav1', false)]), 'av1');
  assert.equal(failed.ok, true);
  assert.match(failed.note ?? '', /libaom-av1/);
  const none = softwareChoice(caps(['libx264']), 'av1');
  assert.equal(none.ok, false);
  assert.match(none.reason ?? '', /libsvtav1 or libaom-av1/);
});

test('AV1 on a family whose devices cannot encode it runs on the CPU, with a note', () => {
  const pascal = caps(['libsvtav1', 'av1_nvenc', 'h264_nvenc'], [t('nvidia:0', 'nvenc', 'h264', 'h264_nvenc', true), t('nvidia:0', 'nvenc', 'av1', 'av1_nvenc', false)]);
  const c = codecChoice(pascal, 'av1', 'nvenc');
  assert.equal(c.ok, true);
  assert.match(c.note ?? '', /RTX 40/);
  // Without a software AV1 encoder that is not possible.
  const noSw = caps(['av1_nvenc', 'h264_nvenc'], [t('nvidia:0', 'nvenc', 'h264', 'h264_nvenc', true), t('nvidia:0', 'nvenc', 'av1', 'av1_nvenc', false)]);
  assert.equal(codecChoice(noSw, 'av1', 'nvenc').ok, false);
  // An Ada card encodes it itself.
  const ada = caps(['av1_nvenc'], [t('nvidia:0', 'nvenc', 'av1', 'av1_nvenc', true)]);
  assert.deepEqual(codecChoice(ada, 'av1', 'nvenc'), { ok: true });
});

test('an AV1 ladder gets half the H.264 rate, no profile and fMP4 HLS', () => {
  const p = { key: '720p', label: '720p', width: 1280, height: 720, bitrate_kbps: 3000, audio_kbps: 128, profile: 'high' };
  const r = renditionOf(p, { codec: 'av1' });
  assert.equal(r.video.codec, 'av1');
  assert.equal(r.video.bitrate_kbps, 1500);
  assert.equal(r.video.profile, undefined);
  const plan = buildLadders(
    { sources: ['src'], presets: ['720p'], codec: 'av1', hw: 'auto', gop_s: 2, hls: true, dash: true },
    [{ id: 'src' }],
    [],
    [],
  );
  const hls = plan.streams[0].outputs.find((o: { type: string }) => o.type === 'hls');
  assert.equal(hls.container, 'fmp4');
});
