// Per-viewer preferences kept in localStorage. Storage can be unavailable (private mode), so every
// access is wrapped and the page works without it.

import type { StatusKey } from './status';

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

/** The stream list as a table (`lijst`), a one-line table (`compact`) or tiles (`raster`). */
export type StreamView = 'lijst' | 'compact' | 'raster';
/** The stream list filter: one of the five states of the status board (lib/status.ts), or all. */
export type StreamFilter = 'all' | StatusKey;
/** Size of the tiles in the grid: more small ones or fewer big ones. */
export type TileSize = 's' | 'm' | 'l';

function readTileSize(): TileSize {
  const v = read('gammity-tilesize');
  return v === 's' || v === 'l' ? v : 'm';
}

function readView(): StreamView {
  const v = read('gammity-streamview');
  return v === 'raster' || v === 'compact' ? v : 'lijst';
}

class Prefs {
  streamView = $state<StreamView>(readView());
  /** Not persisted: the Overview sets it to jump to the streams of one state. */
  streamFilter = $state<StreamFilter>('all');

  tileSize = $state<TileSize>(readTileSize());

  /** In a cluster: the node filter of the stream list, `all` (every node) or a node id. */
  streamNode = $state<string>(read('gammity-streamnode') ?? 'all');

  setStreamNode(node: string) {
    this.streamNode = node;
    write('gammity-streamnode', node);
  }

  setTileSize(size: TileSize) {
    this.tileSize = size;
    write('gammity-tilesize', size);
  }

  setView(view: StreamView) {
    this.streamView = view;
    write('gammity-streamview', view);
  }
}

export const prefs = new Prefs();
