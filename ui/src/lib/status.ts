// The status model of the stream pages. One reducer turns a stream row into one of five states, and
// the counts of the five states always add up to the number of streams (the old Overview said
// "0 of 2 online" next to "0 errors, all clear" because waiting streams were counted nowhere).
//
//   on air     the stream delivers and nothing is wrong
//   degraded   on air, but something needs a look: CC errors, an output that does not run, a missing
//              key, a black or frozen picture
//   waiting    no signal yet (starting), an on-demand stream that waits for a viewer (idle), or a
//              stream without any input and without a fallback (no_input: not an error)
//   off air    the stream is enabled but delivers nothing (the API calls this state "error")
//   disabled   turned off in the config
//
// Only type imports here, so the unit test can load this file without a bundler.

import type { HistoryBucket, HistoryStream, StreamRow } from './api-types';

export type StatusKey = 'onair' | 'degraded' | 'waiting' | 'offair' | 'disabled';

/** The states in the order they are shown: counts, filters and lamps. */
export const STATUS_ORDER: readonly StatusKey[] = ['onair', 'degraded', 'waiting', 'offair', 'disabled'];

/** The words of the states (sentence case where a sentence starts with them). */
export const STATUS_WORD: Record<StatusKey, string> = {
  onair: 'On air',
  degraded: 'Degraded',
  waiting: 'Waiting',
  offair: 'Off air',
  disabled: 'Disabled',
};

/** What a row needs for the reducer; the live rows have more. */
export type StatusRow = Pick<
  StreamRow,
  'status' | 'cc_errors_1m' | 'outputs_running' | 'outputs_total' | 'ca' | 'quality'
>;

/** Why an on-air stream counts as degraded, in words; empty when it is fine. */
export function degradedReasons(row: StatusRow): string[] {
  if (row.status !== 'onair') return [];
  const out: string[] = [];
  if (row.cc_errors_1m > 0) out.push(`${row.cc_errors_1m} CC ${row.cc_errors_1m === 1 ? 'error' : 'errors'} in the last minute`);
  if (row.outputs_total > 0 && row.outputs_running < row.outputs_total) {
    out.push(`${row.outputs_total - row.outputs_running} of ${row.outputs_total} outputs not running`);
  }
  if (row.ca === 'key_problem') out.push('descrambling has no usable key');
  else if (row.ca === 'scrambled_out') out.push('the output still carries scrambled packets');
  const q = row.quality?.state;
  if (q === 'black') out.push('black picture');
  else if (q === 'frozen') out.push('frozen picture');
  else if (q === 'silent') out.push('silent audio');
  return out;
}

/** The state of one stream. */
export function statusOf(row: StatusRow): StatusKey {
  switch (row.status) {
    case 'off':
      return 'disabled';
    case 'error':
      return 'offair';
    case 'starting':
    case 'idle':
    case 'no_input':
      return 'waiting';
    default:
      return degradedReasons(row).length > 0 ? 'degraded' : 'onair';
  }
}

export type Tally = Record<StatusKey, number> & { total: number };

/** The counts per state. `onair + degraded + waiting + offair + disabled === total`, always. */
export function tally(rows: readonly StatusRow[]): Tally {
  const t: Tally = { onair: 0, degraded: 0, waiting: 0, offair: 0, disabled: 0, total: 0 };
  for (const r of rows) {
    t[statusOf(r)] += 1;
    t.total += 1;
  }
  return t;
}

/** The sentence over the lamps: "30 streams: 20 on air, 1 waiting, 9 off air" (zero counts left out). */
export function tallyLine(t: Tally): string {
  const parts = STATUS_ORDER.filter((k) => t[k] > 0).map((k) => `${t[k]} ${STATUS_WORD[k].toLowerCase()}`);
  return `${t.total} ${t.total === 1 ? 'stream' : 'streams'}${parts.length > 0 ? `: ${parts.join(', ')}` : ''}`;
}

/** The shape of a stream's lamp (StatusMark): idle keeps its own dashed ring next to the waiting ring. */
export function markOf(row: StatusRow): 'onair' | 'degraded' | 'starting' | 'idle' | 'error' | 'off' {
  const k = statusOf(row);
  if (k === 'offair') return 'error';
  if (k === 'disabled') return 'off';
  if (k === 'waiting') return row.status === 'idle' || row.status === 'no_input' ? 'idle' : 'starting';
  return k;
}

/** Where a stream sorts when broken streams come first: off air, degraded, waiting, then the rest. */
export const ATTENTION_RANK: Record<StatusKey, number> = { offair: 0, degraded: 1, waiting: 2, onair: 3, disabled: 4 };

/**
 * Since when a stream has been in a bad state, from the history of closed minutes: the start of
 * the unbroken run of minutes (up to now) in which `hit` holds. `null` when the newest minutes do
 * not show it (it began within the current minute: the caller falls back to what it saw itself).
 * In the earliest minute of the run the start is refined by `seconds` (how long the condition
 * lasted in that minute, for off air the seconds without signal).
 */
export function runSince(
  buckets: readonly HistoryBucket[],
  id: string,
  hit: (s: HistoryStream) => boolean,
  seconds?: (s: HistoryStream) => number,
  now = Date.now(),
): number | null {
  let since: number | null = null;
  let newer = now;
  for (let i = buckets.length - 1; i >= 0; i -= 1) {
    const b = buckets[i];
    const s = b.streams[id];
    // A gap between this minute and the newer part ends the run (the first minute may end up to 90 s ago).
    if (newer - (b.ts_ms + b.seconds * 1000) > 90_000) break;
    if (!s || !hit(s)) break;
    const lasted = seconds ? Math.min(b.seconds, seconds(s)) : b.seconds;
    since = b.ts_ms + Math.max(0, b.seconds - lasted) * 1000;
    newer = b.ts_ms;
  }
  return since;
}
