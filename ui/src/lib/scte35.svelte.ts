// SCTE-35 ad cues of one stream: `GET /streams/{id}/scte35`, reloaded when a `scte35` stream
// event arrives (and every 10 s as a fallback), and manual insertion.
import { api, errorText } from './api';
import type { Scte35CueInfo, Scte35InsertRequest, Scte35InsertResult, Scte35Response, StreamEventInfo } from './api-types';
import { toasts } from './toast.svelte';

export class Scte35State {
  data = $state<Scte35Response | null>(null);
  failure = $state<string | null>(null);
  busy = $state(false);
  #id: string;
  #timer: number | undefined;
  #seen = 0;

  constructor(id: string) {
    this.#id = id;
  }

  /** Starts loading; returns the function that stops it. */
  start(): () => void {
    void this.load();
    this.#timer = window.setInterval(() => void this.load(), 10_000);
    return () => window.clearInterval(this.#timer);
  }

  /** Reloads when the newest `scte35` event is newer than the last one seen. */
  follow(events: StreamEventInfo[]) {
    const newest = events.filter((e) => e.kind === 'scte35').reduce((m, e) => Math.max(m, e.at_ms), 0);
    if (newest > this.#seen) {
      this.#seen = newest;
      void this.load();
    }
  }

  async load() {
    try {
      this.data = await api.get<Scte35Response>(`/streams/${encodeURIComponent(this.#id)}/scte35`);
      this.failure = null;
    } catch (e) {
      this.failure = errorText(e);
    }
  }

  async insert(body: Scte35InsertRequest): Promise<Scte35InsertResult | null> {
    this.busy = true;
    try {
      const r = await api.post<Scte35InsertResult>(`/streams/${encodeURIComponent(this.#id)}/scte35`, body);
      toasts.show(
        'ok',
        body.type === 'out'
          ? `Ad break started (event ${r.event_id}${body.duration_s ? `, ${body.duration_s} s` : ''}).`
          : `Return to the programme sent (event ${r.event_id}).`,
      );
      window.setTimeout(() => void this.load(), 1000);
      return r;
    } catch (e) {
      toasts.show('bad', `Cue not inserted: ${errorText(e)}`);
      return null;
    } finally {
      this.busy = false;
    }
  }
}

/** Milliseconds as seconds with up to three decimals. */
export function seconds(ms: number): string {
  return `${Number((ms / 1000).toFixed(3))} s`;
}

/** "Out", "In" or the command name. */
export function cueLabel(c: Scte35CueInfo): string {
  if (c.kind === 'out') return 'Out';
  if (c.kind === 'in') return 'In';
  if (c.cancel) return 'Cancel';
  return c.command;
}
