// Per-viewer preferences kept in localStorage. Storage can be unavailable (private mode), so every
// access is wrapped and the page works without it.

import type { StreamState } from './api-types';

function read(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function write(key: string, value: string) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // The preference then lasts for this page view only.
  }
}

export type StreamView = 'lijst' | 'raster';
export type StreamFilter = 'all' | StreamState;

class Prefs {
  railExpanded = $state(read('gammity-rail') === 'open');
  streamView = $state<StreamView>(read('gammity-streamview') === 'raster' ? 'raster' : 'lijst');
  /** Not persisted: the Overzicht tiles set it to jump to the faulty streams. */
  streamFilter = $state<StreamFilter>('all');

  toggleRail() {
    this.railExpanded = !this.railExpanded;
    write('gammity-rail', this.railExpanded ? 'open' : 'closed');
  }

  setView(view: StreamView) {
    this.streamView = view;
    write('gammity-streamview', view);
  }
}

export const prefs = new Prefs();
