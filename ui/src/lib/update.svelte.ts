// The dashboard's view of the update helper: `GET /system/update` polled while someone looks (or
// while an update runs), and the one way to start an update. The Updates block in Settings and
// the notice in the top bar share it.
import { api, errorText } from './api';
import type { UpdateStatus, UpdateStatusFile } from './api-types';
import { isFinal, updaterState, type UpdaterState } from './updatestate';

const FAST_MS = 2000;
const SLOW_MS = 60_000;

class UpdateStore {
  status = $state.raw<UpdateStatus | null>(null);
  /** The server did not answer the last poll (it restarts during an update). */
  unreachable = $state(false);
  /** Why the status could not be loaded for a reason other than a restart. */
  failure = $state<string | null>(null);
  starting = $state(false);
  /** Why starting failed. */
  error = $state<string | null>(null);
  /** The page is about to reload into the new version. */
  reloading = $state(false);

  #watchers = 0;
  #timer: number | undefined;
  /** This page saw the update run, so its end is news to this page. */
  #sawRunning = false;

  get run(): UpdateStatusFile | null {
    return this.status?.api?.run ?? null;
  }

  get running(): boolean {
    const run = this.run;
    return run != null && !isFinal(run.state);
  }

  get state(): UpdaterState {
    return updaterState(this.status?.api);
  }

  /** Starts polling; call the returned function to stop (the poll ends with the last watcher). */
  watch(): () => void {
    this.#watchers++;
    void this.refresh();
    let stopped = false;
    return () => {
      if (stopped) return;
      stopped = true;
      this.#watchers = Math.max(0, this.#watchers - 1);
      if (this.#watchers === 0 && !this.running) window.clearTimeout(this.#timer);
    };
  }

  async refresh(): Promise<void> {
    window.clearTimeout(this.#timer);
    try {
      this.status = await api.get<UpdateStatus>('/system/update');
      this.unreachable = false;
      this.failure = null;
    } catch (e) {
      // While an update restarts the service the poll fails for a while; that is expected.
      if (this.#sawRunning) this.unreachable = true;
      else this.failure = errorText(e);
    }
    this.#afterPoll();
  }

  #afterPoll() {
    if (this.running) this.#sawRunning = true;
    else if (!this.unreachable && this.#sawRunning) {
      this.#sawRunning = false;
      // The dashboard is part of the binary: after an update this page watched, load the new one.
      if (this.run?.state === 'done' && !this.reloading) {
        this.reloading = true;
        window.setTimeout(() => location.reload(), 2500);
      }
    }
    if (this.#watchers > 0 || this.running || this.unreachable) {
      const fast = this.running || this.unreachable;
      this.#timer = window.setTimeout(() => void this.refresh(), fast ? FAST_MS : SLOW_MS);
    }
  }

  /** Asks the helper to install `version` (a tag, `vX.Y.Z`). */
  async start(version: string): Promise<void> {
    this.starting = true;
    this.error = null;
    try {
      await api.post('/system/update', { version });
      this.#sawRunning = true;
      await this.refresh();
    } catch (e) {
      this.error = errorText(e);
    } finally {
      this.starting = false;
    }
  }
}

export const update = new UpdateStore();
