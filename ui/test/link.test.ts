// The helpers of the link pages: keys made in the browser, validation in words, the hand-over for
// the other server, what the review dialog shows of a key, and the summary of an upstream stream.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  catalogueChoices,
  generateKey,
  handoverFor,
  hintsText,
  idProblem,
  keyProblem,
  lagText,
  maskKeys,
  notShared,
  notSharedText,
  peerMark,
  ratesFrom,
  skewText,
  upstreamMark,
  urlProblem,
} from '../src/lib/link.ts';

test('a generated key is 32 random bytes as 64 hex digits and always passes the length check', () => {
  const key = generateKey();
  assert.match(key, /^[0-9a-f]{64}$/);
  assert.equal(keyProblem(key), null);
  assert.notEqual(generateKey(), key);
  // The bytes come from the random source given, not from Math.random.
  assert.equal(generateKey((b) => b.fill(255)), 'ff'.repeat(32));
});

test('keys: short ones are refused, an environment reference and the stored placeholder pass', () => {
  assert.equal(keyProblem(''), 'Generate a key or enter one.');
  assert.equal(keyProblem('too-short'), 'A key is at least 32 characters long.');
  assert.equal(keyProblem('${env:EDGE_KEY}'), null);
  assert.equal(keyProblem('***'), null);
});

test('ids and addresses are checked in words', () => {
  assert.equal(idProblem('edge-1', [], 'peer'), null);
  assert.equal(idProblem('Edge', [], 'peer'), 'Use lower case letters, digits, - and _ only.');
  assert.equal(idProblem('edge', ['edge'], 'peer'), 'There is already a peer with this id.');
  assert.equal(urlProblem('https://origin.example.com:8443', false), null);
  assert.match(urlProblem('http://origin.example.com', false) ?? '', /Allow plain HTTP/);
  assert.equal(urlProblem('http://origin.example.com', true), null);
  assert.match(urlProblem('https://origin.example.com/api', false) ?? '', /without a path/);
  assert.match(urlProblem('https://user:pw@origin.example.com', false) ?? '', /user name/);
  assert.match(urlProblem('origin', false) ?? '', /not an address/);
});

test('states are named for what is wrong, with a shape for each', () => {
  assert.deepEqual(upstreamMark('unauthorized'), { mark: 'error', label: 'Key refused' });
  assert.deepEqual(upstreamMark('up'), { mark: 'onair', label: 'Connected' });
  assert.equal(peerMark({ enabled: false, usable: true, sessions: 0 }).label, 'Disabled');
  assert.equal(peerMark({ enabled: true, usable: false, sessions: 0 }).label, 'Key unusable');
  assert.equal(peerMark({ enabled: true, usable: true, sessions: 2 }).label, 'Pulling 2 streams');
  assert.equal(skewText(120), 'in step');
  assert.equal(skewText(2400), '2.4 s ahead');
  assert.equal(skewText(-31_000), '31 s behind');
  assert.equal(skewText(null), null);
});

test('the hand-over holds what the other server needs and the entry to add there', () => {
  const peer = handoverFor({ kind: 'peer', id: 'edge', key: 'k'.repeat(40), linkId: 'origin', url: 'https://origin.example.com' });
  assert.deepEqual(peer.entry, { id: 'origin', url: 'https://origin.example.com', peer: 'edge', key: 'k'.repeat(40) });
  assert.deepEqual(peer.lines.map((l) => l.label), ['Address of this server', 'Link id of this server', 'Your peer id', 'Key']);
  const up = handoverFor({ kind: 'upstream', id: 'edge', key: 'k'.repeat(40), linkId: 'origin', url: 'https://origin.example.com' });
  assert.deepEqual(up.entry, { id: 'edge', key: 'k'.repeat(40) });
});

test('the review never shows a key that was just made, and keeps the references readable', () => {
  const link = {
    peers: [
      { id: 'a', key: 'x'.repeat(64) },
      { id: 'b', key: '***', previous_key: '***' },
      { id: 'c', key: '${env:C_KEY}' },
    ],
    upstreams: [{ id: 'u', url: 'https://u.example.com', key: 'y'.repeat(64), previous_key: 'z'.repeat(40) }],
  };
  const masked = maskKeys(link);
  assert.equal(masked.peers[0].key, '(new key)');
  assert.equal(masked.peers[1].key, '***');
  assert.equal(masked.peers[2].key, '${env:C_KEY}');
  assert.equal(masked.upstreams[0].key, '(new key)');
  assert.equal(masked.upstreams[0].previous_key, '(new key)');
  assert.ok(!JSON.stringify(masked).includes('x'.repeat(64)));
  // The original is untouched: it is what gets saved.
  assert.equal(link.peers[0].key, 'x'.repeat(64));
});

test('what an upstream does not share is named, and its timing facts read as one line', () => {
  const summary = { dvr: true, dvr_mirror: false, epg: false, on_demand: true, preview: false };
  assert.deepEqual(notShared(summary), ['preview', 'guide']);
  assert.equal(notSharedText(['preview']), 'Preview not shared by the upstream');
  assert.equal(notSharedText(['preview', 'guide']), 'Preview and guide not shared by the upstream');
  assert.equal(notSharedText([]), null);
  assert.equal(hintsText({ keyframe_interval_ms: 2000, segment_s: 6, start_s: 0, timeout_s: 5, srt_latency_ms: 200 }, true), 'keyframes every 2 s, segments 6 s, on demand');
  assert.equal(hintsText({ start_s: 8, timeout_s: 5, srt_latency_ms: 200 }, true), 'on demand, starts in up to 8 s');
  assert.equal(hintsText(null, false), 'always running');
});

test('the stream picker lists the streams of every upstream once, matches names, and shows the state', () => {
  const pages = [
    { upstream: 'hq', page: { upstream: 'hq', truncated: false, streams: [{ id: 'npo1', name: 'NPO 1', category: 'news', codecs: ['h264', 'aac'], on_air: true }, { id: 'rtl4', name: 'RTL 4', on_air: false }] } },
    { upstream: 'dr', page: { upstream: 'dr', truncated: false, streams: [{ id: 'npo1', name: 'NPO 1 (backup)' }, { id: 'bbc1' }] } },
    { upstream: 'gone', page: null },
  ];
  const all = catalogueChoices(pages, '');
  assert.deepEqual(all.map((c) => c.value), ['npo1', 'rtl4', 'bbc1']);
  assert.equal(all[0].title, 'NPO 1 (npo1)');
  assert.equal(all[0].detail, 'hq · news · H.264 AAC');
  assert.equal(all[1].status, 'off');
  assert.deepEqual(catalogueChoices(pages, 'rtl').map((c) => c.value), ['rtl4']);
  assert.deepEqual(catalogueChoices(pages, 'NEWS').map((c) => c.value), ['npo1']);
});

test('bit rates of the pulls come from two byte counters', () => {
  const first = ratesFrom(new Map(), [{ id: 1, bytes: 1000 }], 10_000);
  assert.equal(first.rates.size, 0, 'a new pull has no rate yet');
  const second = ratesFrom(first.next, [{ id: 1, bytes: 126_000 }, { id: 2, bytes: 0 }], 11_000);
  assert.equal(second.rates.get(1), 1_000_000);
  assert.equal(second.rates.has(2), false);
  // Two updates a few milliseconds apart do not make a rate (and keep the older counter as the base).
  const quick = ratesFrom(second.next, [{ id: 1, bytes: 6_126_000 }], 11_020);
  assert.equal(quick.rates.size, 0);
  assert.deepEqual(quick.next.get(1), { bytes: 126_000, at: 11_000 });
});

test('the lag of a copy is told to the second up to an hour', () => {
  assert.equal(lagText(0.4), '0 s');
  assert.equal(lagText(34), '34 s');
  assert.equal(lagText(754), '12 min 34 s');
  assert.equal(lagText(7500), '2 h 5 min');
  assert.equal(lagText(7200), '2 h');
});

import { sharePreset } from '../src/lib/link.ts';
test('share presets: everything is the default without the archive copy, live only drops catch-up', () => {
  assert.equal(sharePreset(['ts', 'meta', 'epg', 'preview', 'dvr']), 'everything');
  assert.equal(sharePreset(['dvr', 'preview', 'epg', 'meta', 'ts']), 'everything');
  assert.equal(sharePreset(['ts', 'meta', 'epg', 'preview']), 'live');
  assert.equal(sharePreset(['ts', 'meta', 'epg', 'preview', 'dvr', 'dvr_mirror']), 'custom');
  assert.equal(sharePreset(['ts']), 'custom');
});
