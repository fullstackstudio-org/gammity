// What is on air and what follows on one EPG channel, for the overlay of the live player. It
// asks the server once, again when the programme on air ends, and at least every minute.

import { api } from './api';
import type { EpgNowNext } from './api-types';

export class EpgNow {
  data = $state<EpgNowNext | null>(null);

  /** Starts reading `channel` of `source`; returns the stop function (for an `$effect`). */
  watch(source: string, channel: string): () => void {
    const path = `/epg/channels/${encodeURIComponent(channel)}/now?source=${encodeURIComponent(source)}`;
    let alive = true;
    let timer: number | undefined;
    const load = async () => {
      try {
        const next = await api.get<EpgNowNext>(path);
        if (!alive) return;
        this.data = next;
        const end = next.now ? Date.parse(next.now.stop) : Number.NaN;
        timer = window.setTimeout(load, Number.isNaN(end) ? 60_000 : Math.min(60_000, Math.max(1500, end - Date.now() + 1000)));
      } catch {
        if (!alive) return;
        // The header says what is wrong with the guide; the player just shows nothing.
        this.data = null;
        timer = window.setTimeout(load, 60_000);
      }
    };
    void load();
    return () => {
      alive = false;
      window.clearTimeout(timer);
      this.data = null;
    };
  }
}

/** How far through a programme `now` is, 0 to 1. */
export function progressOf(start: string, stop: string, now: number): number {
  const a = Date.parse(start);
  const b = Date.parse(stop);
  if (!(b > a)) return 0;
  return Math.min(1, Math.max(0, (now - a) / (b - a)));
}
