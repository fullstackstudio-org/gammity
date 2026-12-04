// The RIST link figures in words: `npm run test:unit`.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TransportInfo } from '../src/lib/api-types.ts';
import { qualityText, rttText, transportFacts, transportLine } from '../src/lib/transport.ts';

const t = (over: Partial<TransportInfo> = {}): TransportInfo => ({
  bitrate_bps: 8_100_000,
  buffer_ms: 40,
  lost: 0,
  missing: 41,
  packets: 1000,
  peers: 2,
  protocol: 'rist',
  quality_hundredths: 9980,
  recovered: 41,
  retransmitted: 12,
  rtt_us: 12_000,
  ...over,
});

test('rtt and quality read as the operator says them', () => {
  assert.equal(rttText(12_000), '12 ms');
  assert.equal(rttText(800), '0.8 ms');
  assert.equal(rttText(0), '-');
  assert.equal(qualityText(9980), '99.8 %');
  assert.equal(qualityText(10000), '100.0 %');
});

test('an input line shows recovered and lost, an output line shows what was sent and resent', () => {
  assert.equal(transportLine(t(), 'input'), '2 peers · RTT 12 ms · 8.10 Mbit/s · recovered 41 / lost 0 · quality 99.8 %');
  assert.equal(transportLine(t(), 'output'), '2 peers · RTT 12 ms · 8.10 Mbit/s · 1,000 packets, 12 resent · quality 99.8 %');
});

test('lost packets, no peer and a poor link are flagged', () => {
  const bad = (facts: ReturnType<typeof transportFacts>) => facts.filter((f) => f.bad).map((f) => f.label);
  assert.deepEqual(bad(transportFacts(t(), 'input')), []);
  assert.deepEqual(bad(transportFacts(t({ lost: 3 }), 'input')), ['Lost']);
  assert.deepEqual(bad(transportFacts(t({ peers: 0, rtt_us: 0 }), 'output')), ['Peers']);
  assert.deepEqual(bad(transportFacts(t({ quality_hundredths: 9000 }), 'output')), ['Quality']);
});
