// The live state of the transcoders and the probed capabilities. The transcoder status has no
// WebSocket topic: it is polled every two seconds while a page that shows it is open. The
// capabilities are read once (the first read runs the probe on the server, which can take a few
// seconds) and again on demand.

import { api, ApiFailure, errorText } from '../api';
import type { TranscodingCapabilities } from '../api-types';
import type { TcStatus } from './types';

const POLL_MS = 2000;
const HISTORY = 30;

class TranscodeLive {
  list = $state.raw<TcStatus[]>([]);
  loaded = $state(false);
  /** The last speeds per transcoder (about a minute at the poll rate), for the sparkline of a row. */
  speeds = $state.raw<Record<string, number[]>>({});
  /** The server runs no transcoder manager (HTTP 503). */
  unavailable = $state(false);
  error = $state<string | null>(null);

  caps = $state.raw<TranscodingCapabilities | null>(null);
  capsLoading = $state(false);
  capsError = $state<string | null>(null);

  private watchers = 0;
  private timer: number | undefined;
  private busy = false;

  /** Starts polling; the returned function stops it (call it from the page's cleanup). */
  watch(): () => void {
    this.watchers += 1;
    if (this.watchers === 1) void this.tick();
    return () => {
      this.watchers = Math.max(0, this.watchers - 1);
      if (this.watchers === 0) {
        window.clearTimeout(this.timer);
        this.timer = undefined;
      }
    };
  }

  private async tick() {
    if (this.busy) return;
    this.busy = true;
    try {
      this.list = await api.get<TcStatus[]>('/transcoders');
      const next: Record<string, number[]> = {};
      for (const t of this.list) {
        const v = t.progress?.speed;
        const old = this.speeds[t.id] ?? [];
        next[t.id] = t.state === 'running' && typeof v === 'number' ? [...old, v].slice(-HISTORY) : [];
      }
      this.speeds = next;
      this.unavailable = false;
      this.error = null;
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 503) {
        this.unavailable = true;
        this.list = [];
        this.error = null;
      } else this.error = errorText(e);
    } finally {
      this.loaded = true;
      this.busy = false;
    }
    if (this.watchers > 0) this.timer = window.setTimeout(() => void this.tick(), POLL_MS);
  }

  /** Reads the capabilities once; `force` runs the probe again on the server. */
  async loadCaps(force = false) {
    if (this.capsLoading) return;
    if (this.caps && !force) return;
    this.capsLoading = true;
    this.capsError = null;
    try {
      this.caps = force
        ? await api.post<TranscodingCapabilities>('/transcoding/capabilities/refresh')
        : await api.get<TranscodingCapabilities>('/transcoding/capabilities');
    } catch (e) {
      this.capsError = errorText(e);
    } finally {
      this.capsLoading = false;
    }
  }

  /** Reads only the GPU table again (it changes with every session), keeping the probe result. */
  async refreshGpus() {
    try {
      const next = await api.get<TranscodingCapabilities>('/transcoding/capabilities');
      this.caps = next;
    } catch {
      // The panel keeps what it has.
    }
  }

  status(id: string): TcStatus | undefined {
    return this.list.find((t) => t.id === id);
  }

  /** Restarts the worker of a transcoder; throws with the server's message. */
  async restart(id: string) {
    await api.post(`/transcoders/${encodeURIComponent(id)}/restart`);
    await this.tick();
  }
}

export const transcodeLive = new TranscodeLive();
