// "Since when" of a stream's state, for the Overview and the stream list. The history of closed
// minutes tells it for streams that have been off air or degraded for a while; a stream that
// changed within the current minute is dated by when this browser first saw it in that state.

import type { StreamRow } from './api-types';
import { live } from './live.svelte';
import { runSince, statusOf, type StatusKey } from './status';

const seen = new Map<string, { key: StatusKey; at: number }>();

/** Notes the state of every stream; call it whenever the rows change (an effect of the page). */
export function trackStates(rows: readonly StreamRow[], now: number): void {
  for (const s of rows) {
    const key = statusOf(s);
    const had = seen.get(s.id);
    if (!had || had.key !== key) seen.set(s.id, { key, at: now });
  }
}

/** Unix ms since when the stream has been off air or degraded; null when unknown or when it is fine. */
export function stateSince(id: string, key: StatusKey): number | null {
  if (key === 'offair') {
    const run = runSince(live.history, id, (h) => h.no_signal_seconds > 0, (h) => h.no_signal_seconds, live.now);
    if (run) return run;
  } else if (key === 'degraded') {
    const run = runSince(live.history, id, (h) => h.cc_errors > 0, undefined, live.now);
    if (run) return run;
  } else {
    return seen.get(id)?.key === key ? seen.get(id)!.at : null;
  }
  const had = seen.get(id);
  return had && had.key === key ? had.at : null;
}
