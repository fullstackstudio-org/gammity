// Unit test of the status reducer: `npm run test:unit` (Node 24 runs TypeScript directly).
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { markOf, statusOf, tally, tallyLine, type StatusRow } from '../src/lib/status.ts';

const row = (over: Partial<StatusRow> = {}): StatusRow => ({
  status: 'onair',
  cc_errors_1m: 0,
  outputs_running: 1,
  outputs_total: 1,
  ca: null,
  quality: null,
  ...over,
});

test('each API state maps to one of the five', () => {
  assert.equal(statusOf(row()), 'onair');
  assert.equal(statusOf(row({ status: 'error' })), 'offair');
  assert.equal(statusOf(row({ status: 'starting' })), 'waiting');
  assert.equal(statusOf(row({ status: 'idle' })), 'waiting');
  assert.equal(statusOf(row({ status: 'off' })), 'disabled');
  // A stream without any input is waiting, calmly (not off air), with the idle mark.
  assert.equal(statusOf(row({ status: 'no_input' })), 'waiting');
  assert.equal(markOf(row({ status: 'no_input' })), 'idle');
});

test('an on-air stream with a problem is degraded, others never are', () => {
  assert.equal(statusOf(row({ cc_errors_1m: 3 })), 'degraded');
  assert.equal(statusOf(row({ outputs_running: 0 })), 'degraded');
  assert.equal(statusOf(row({ ca: 'key_problem' })), 'degraded');
  assert.equal(statusOf(row({ ca: 'descrambled' })), 'onair');
  assert.equal(statusOf(row({ quality: { state: 'frozen' } })), 'degraded');
  assert.equal(statusOf(row({ quality: { state: 'loud' } })), 'onair');
  assert.equal(statusOf(row({ status: 'error', cc_errors_1m: 9 })), 'offair');
});

test('the counts add up to the total, also with zero and with every state', () => {
  assert.deepEqual(tally([]), { onair: 0, degraded: 0, waiting: 0, offair: 0, disabled: 0, total: 0 });
  const rows: StatusRow[] = [
    ...Array.from({ length: 20 }, () => row()),
    ...Array.from({ length: 9 }, () => row({ status: 'error' })),
    row({ status: 'idle' }),
    row({ status: 'off' }),
    row({ cc_errors_1m: 2 }),
    row({ status: 'starting' }),
  ];
  const t = tally(rows);
  assert.equal(t.total, 33);
  assert.equal(t.onair + t.degraded + t.waiting + t.offair + t.disabled, t.total);
  assert.deepEqual([t.onair, t.degraded, t.waiting, t.offair, t.disabled], [20, 1, 2, 9, 1]);
});

test('the line leaves zero counts out and reads as one sentence', () => {
  const rows = [...Array.from({ length: 20 }, () => row()), ...Array.from({ length: 9 }, () => row({ status: 'error' })), row({ status: 'idle' })];
  assert.equal(tallyLine(tally(rows)), '30 streams: 20 on air, 1 waiting, 9 off air');
  assert.equal(tallyLine(tally([row()])), '1 stream: 1 on air');
  assert.equal(tallyLine(tally([])), '0 streams');
});

test('runSince finds the start of the unbroken run of bad minutes', async () => {
  const { runSince } = await import('../src/lib/status.ts');
  const now = 10 * 60_000 + 20_000;
  const bucket = (minute: number, noSignal: number | null) => ({
    ts_ms: minute * 60_000,
    seconds: 60,
    fleet: { clients: 0, errors: 0, in_bps: 0, onair: 0, out_bps: 0 },
    streams: noSignal === null ? {} : { a: { avg_bitrate_bps: 0, cc_errors: 0, no_signal_seconds: noSignal } },
  });
  const hit = (s: { no_signal_seconds: number }) => s.no_signal_seconds > 0;
  const secs = (s: { no_signal_seconds: number }) => s.no_signal_seconds;
  // Minutes 6 and 7 are clean, 8 had 30 s without signal, 9 a full minute: the run starts 30 s into minute 8.
  const buckets = [bucket(6, null), bucket(7, null), bucket(8, 30), bucket(9, 60)];
  assert.equal(runSince(buckets, 'a', hit, secs, now), 8 * 60_000 + 30_000);
  // A clean newest minute: the stream is only now in trouble, so there is no run to report.
  assert.equal(runSince([bucket(8, 60), bucket(9, null)], 'a', hit, secs, now), null);
  // A gap in the history ends the run.
  assert.equal(runSince([bucket(5, 60), bucket(9, 60)], 'a', hit, secs, now), 9 * 60_000);
});
