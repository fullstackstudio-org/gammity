// Unit test of the detailed stream row (src/lib/streamrow.ts): `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  bareAddress,
  codecWord,
  dvrSummary,
  hoursWord,
  inputLines,
  modeOf,
  onBackup,
  outputKindLabels,
  outputLines,
  transcodeSummary,
} from '../src/lib/streamrow.ts';

test('start mode comes from on_demand', () => {
  assert.equal(modeOf({ id: 'a' }), 'Always on');
  assert.equal(modeOf({ id: 'a', on_demand: { idle_timeout_s: 30 } }), 'On demand');
  assert.equal(modeOf(undefined), 'Always on');
});

test('inputs: failover order, states and the backup on air', () => {
  const inputs = [
    { id: 'main', type: 'udp', address: '239.0.0.1', port: 5000 },
    { id: 'backup', type: 'http', url: 'http://user:secret@example.test/live.ts?token=x' },
    { id: 'spare', type: 'file', path: '/srv/slate.ts', enabled: false },
  ];
  const lines = inputLines(inputs, 'backup', false);
  assert.deepEqual(
    lines.map((l) => [l.id, l.state, l.priority]),
    [
      ['main', 'standby', 1],
      ['backup', 'active', 2],
      ['spare', 'off', 3],
    ],
  );
  // Credentials and query are gone; the row shows the address without its scheme.
  assert.equal(lines[1].target, 'http://example.test/live.ts');
  assert.equal(lines[1].address, 'example.test/live.ts');
  assert.equal(onBackup(lines), 2);
  assert.equal(onBackup(inputLines(inputs, 'main', false)), null);
  // A stream that is down: every enabled input without signal.
  assert.deepEqual(
    inputLines(inputs, null, true).map((l) => l.state),
    ['failed', 'failed', 'off'],
  );
  assert.equal(bareAddress('srt caller host:9000'), 'srt caller host:9000');
});

test('transcoding summary: biggest rendition and the count, or nothing', () => {
  assert.equal(transcodeSummary({ id: 'a' }, []), null);
  assert.equal(transcodeSummary({ id: 'a', transcode: { enabled: false, renditions: [{ id: 'x', video: { codec: 'h264' } }] } }, []), null);
  const ladder = {
    id: 'a',
    transcode: {
      renditions: [
        { id: 'sd', video: { codec: 'h264', height: 480 } },
        { id: 'hd', video: { codec: 'h264', height: 720 } },
        { id: 'ld', video: { codec: 'h264', height: 360 } },
      ],
    },
  };
  assert.deepEqual(transcodeSummary(ladder, []), { text: '720p H.264 · 3 renditions', renditions: 3 });
  // One rendition at the source size.
  assert.equal(transcodeSummary({ id: 'a', transcode: { renditions: [{ id: 'h264', video: { codec: 'h264' } }] } }, [])?.text, 'H.264 · 1 rendition');
  // A profile supplies the renditions.
  const profiles = [{ id: 'hevc-hd', renditions: [{ id: 'hd', video: { codec: 'hevc', height: 1080 } }] }];
  assert.deepEqual(transcodeSummary({ id: 'a', transcode: { profile: 'hevc-hd' } }, profiles), {
    text: '1080p HEVC · 1 rendition',
    renditions: 1,
    profile: 'hevc-hd',
  });
  // An unknown profile still says which one.
  assert.equal(transcodeSummary({ id: 'a', transcode: { profile: 'gone' } }, [])?.text, 'Profile gone');
  assert.equal(transcodeSummary({ id: 'a', transcode: { renditions: [{ id: 'c', video: 'copy' }] } }, [])?.text, 'Video copied · 1 rendition');
  assert.equal(codecWord('av1'), 'AV1');
  assert.equal(codecWord(undefined), '');
});

test('DVR summary: depth, retention and fill; nothing without an archive', () => {
  const now = 1_000_000_000;
  assert.equal(dvrSummary({ id: 'a' }, null, now), null);
  const s = dvrSummary({ id: 'a', dvr: { retention_h: 2 } }, { from_ms: now - 3600_000 }, now);
  assert.deepEqual(s, { configured: true, depthS: 3600, retentionH: 2, fill: 0.5, maxGb: null });
  // Recording configured but empty: no depth, no fill.
  assert.deepEqual(dvrSummary({ id: 'a', dvr: {} }, null, now), { configured: true, depthS: null, retentionH: null, fill: null, maxGb: null });
  // Recording turned off, archive still on disk.
  const off = dvrSummary({ id: 'a', dvr: { enabled: false, max_size_gb: 50 } }, { from_ms: now - 7200_000 }, now);
  assert.equal(off?.configured, false);
  assert.equal(off?.maxGb, 50);
  // The fill never passes 100 %.
  assert.equal(dvrSummary({ id: 'a', dvr: { retention_h: 1 } }, { from_ms: now - 9000_000 }, now)?.fill, 1);
  assert.equal(hoursWord(168), '1 w');
  assert.equal(hoursWord(48), '2 d');
  assert.equal(hoursWord(36), '36 h');
});

test('outputs: labels in config order, once each', () => {
  const lines = outputLines([
    { id: 'ts', type: 'http_ts', path: '/live/a' },
    { id: 'hls', type: 'hls' },
    { id: 'ts2', type: 'http_ts', enabled: false },
    { id: 'pic', type: 'preview' },
  ]);
  assert.deepEqual(outputKindLabels(lines), ['HTTP-TS', 'HLS', 'Preview']);
  assert.equal(lines[2].enabled, false);
  assert.equal(lines[0].target, '/live/a');
});
