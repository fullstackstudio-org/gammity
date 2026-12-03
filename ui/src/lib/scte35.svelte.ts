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

/** A break that is running now, derived from the cue list. */
export interface RunningBreak {
  /** Unix milliseconds the out cue was seen. */
  startMs: number;
  /** Planned duration in milliseconds, when the cue carried one. */
  durationMs: number | null;
  eventId: number | null;
  /** Whether the out cue came with the input or was inserted by hand. */
  source: 'input' | 'manual';
}

/** "Input" or "Manual": where a cue of the outgoing stream came from. */
export function sourceWord(c: Pick<Scte35CueInfo, 'source'>): string {
  return c.source === 'manual' ? 'Manual' : 'Input';
}

/** Without a planned duration and without an in cue, a break is not shown longer than this. */
const OPEN_BREAK_LIMIT_MS = 6 * 3600 * 1000;

/**
 * The ad break running at `now`, or null. The newest out/in cue decides (cues come newest first):
 * an out cue opens a break that ends at its in cue, a cancel of its event, or after its planned
 * duration (the stream ends the break itself then).
 */
export function runningBreak(cues: Scte35CueInfo[], now: number): RunningBreak | null {
  const cancelled = new Set(cues.filter((c) => c.cancel && c.event_id != null).map((c) => c.event_id));
  const latest = cues.find((c) => (c.kind === 'out' || c.kind === 'in') && !c.cancel);
  if (!latest || latest.kind !== 'out') return null;
  if (latest.event_id != null && cancelled.has(latest.event_id)) return null;
  const durationMs = latest.duration_ms && latest.duration_ms > 0 ? latest.duration_ms : null;
  const age = now - latest.at_ms;
  if (age < 0 ? false : age > (durationMs ?? OPEN_BREAK_LIMIT_MS)) return null;
  return { startMs: latest.at_ms, durationMs, eventId: latest.event_id ?? null, source: latest.source === 'manual' ? 'manual' : 'input' };
}

/** "0:42" or "1:10:05" for a number of milliseconds. */
export function clockSpan(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = String(s % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${sec}` : `${m}:${sec}`;
}
