// The live state of the transcoding of one stream (`GET /streams/{id}/transcode`). Like the
// transcoder pages it is polled every two seconds while the tab is open; the worker has no
// WebSocket topic. A stream without a transcoding section answers 404 `not_transcoded`, which is
// a state here ("not transcoded"), not an error.

import { api, ApiFailure, errorText } from '../api';
import type { StreamTranscodeStatus } from './types';

const POLL_MS = 2000;

export class InlineLive {
  status = $state.raw<StreamTranscodeStatus | null>(null);
  /** The first answer has arrived. */
  loaded = $state(false);
  /** The server has no transcoding section for this stream (saved config). */
  notTranscoded = $state(false);
  error = $state<string | null>(null);
  restarting = $state(false);

  private timer: number | undefined;
  private alive = false;
  private busy = false;

  constructor(readonly id: string) {}

  private get path() {
    return `/streams/${encodeURIComponent(this.id)}/transcode`;
  }

  /** Starts polling; the returned function stops it (call it from the tab's cleanup). */
  watch(): () => void {
    this.alive = true;
    void this.tick();
    return () => {
      this.alive = false;
      window.clearTimeout(this.timer);
      this.timer = undefined;
    };
  }

  /** Reads once now (after a save, so the tab does not wait for the next poll). */
  async refresh() {
    await this.tick(false);
  }

  private async tick(schedule = true) {
    if (this.busy) return;
    this.busy = true;
    try {
      this.status = await api.get<StreamTranscodeStatus>(this.path);
      this.notTranscoded = false;
      this.error = null;
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 404) {
        this.status = null;
        this.notTranscoded = true;
        this.error = null;
      } else this.error = errorText(e);
    } finally {
      this.loaded = true;
      this.busy = false;
    }
    if (schedule && this.alive) this.timer = window.setTimeout(() => void this.tick(), POLL_MS);
  }

  /** Restarts the worker; throws with the server's message. */
  async restart() {
    this.restarting = true;
    try {
      await api.post(`${this.path}/restart`);
      await this.tick(false);
    } finally {
      this.restarting = false;
    }
  }
}
