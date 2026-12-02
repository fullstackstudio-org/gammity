// The media info of one stream (`GET /streams/{id}/media`), read over REST: the tracks the
// active input delivers and the tracks the stream sends. The server answers from a cached
// sample, so a poll every 10 seconds is cheap, and it only runs while the page is visible: a
// hidden tab asks nothing and reads once when it comes back.

import { api, errorText } from './api';
import type { StreamMedia } from './api-types';

/** Seconds between two reads while the page is visible. */
export const MEDIA_POLL_S = 10;

export class MediaFeed {
  data = $state<StreamMedia | null>(null);
  failure = $state<string | null>(null);
  private busy = false;

  constructor(private readonly id: string) {}

  async load(): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    try {
      this.data = await api.get<StreamMedia>(`/streams/${encodeURIComponent(this.id)}/media`);
      this.failure = null;
    } catch (e) {
      this.failure = errorText(e);
    } finally {
      this.busy = false;
    }
  }

  /** Reads now and then every [`MEDIA_POLL_S`] seconds while the page is visible. Returns the stop function. */
  start(): () => void {
    void this.load();
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') void this.load();
    }, MEDIA_POLL_S * 1000);
    const back = () => {
      if (document.visibilityState === 'visible') void this.load();
    };
    document.addEventListener('visibilitychange', back);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', back);
    };
  }
}
