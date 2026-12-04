// Helpers of the config editors that need no component: the merge after a conflict, which tab of
// a stream a config path belongs to, and JSON helpers.

import type { StreamTab } from './router.svelte';

/** Where a top-level setting of a stream is edited: its tab and whether it is a key setting. */
export interface Placement {
  tab: StreamTab;
  /** `key`: shown directly; `advanced`: in the one Advanced section of that tab; `header`: a header action. */
  area: 'key' | 'advanced' | 'header';
}

/**
 * Every top-level setting of a stream and where its form is. A setting that is not listed lands
 * in Settings > More settings, so a new setting of the schema is never unreachable (the Playwright
 * test `stream-detail` walks the whole schema against this table and the page).
 */
export const STREAM_PLACEMENT: Record<string, Placement> = {
  id: { tab: 'settings', area: 'key' },
  name: { tab: 'settings', area: 'key' },
  description: { tab: 'settings', area: 'key' },
  category: { tab: 'settings', area: 'key' },
  tags: { tab: 'settings', area: 'key' },
  on_demand: { tab: 'settings', area: 'key' },
  epg: { tab: 'settings', area: 'key' },
  tvg_id: { tab: 'settings', area: 'key' },
  logo: { tab: 'settings', area: 'key' },
  image: { tab: 'settings', area: 'key' },
  quality: { tab: 'settings', area: 'key' },
  placement: { tab: 'cluster', area: 'key' },
  align: { tab: 'cluster', area: 'key' },
  enabled: { tab: 'settings', area: 'header' },
  inputs: { tab: 'inputs', area: 'key' },
  backup: { tab: 'inputs', area: 'key' },
  outputs: { tab: 'outputs', area: 'key' },
  play: { tab: 'outputs', area: 'key' },
  cluster: { tab: 'cluster', area: 'advanced' },
  processing: { tab: 'processing', area: 'key' },
  scramble: { tab: 'processing', area: 'advanced' },
  transcode: { tab: 'transcoding', area: 'key' },
  dvr: { tab: 'dvr', area: 'key' },
};

/** Where a setting that has no entry of its own goes. */
export const OTHER_PLACEMENT: Placement = { tab: 'settings', area: 'advanced' };

export function placementOf(key: string): Placement {
  return STREAM_PLACEMENT[key] ?? OTHER_PLACEMENT;
}

/** The tab that shows the setting at `path`. */
export function streamTabOf(path: string): StreamTab {
  return placementOf(path.split(/[.[]/)[0]).tab;
}

export function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

/** Placeholder the server shows instead of a stored secret. */
const SENTINEL = '***';

/**
 * A copy for a new stream cannot carry stored secrets: the server finds the stored value by the
 * path of the stream, and a new stream has none. They are cleared, so the form asks for them.
 */
export function clearStoredSecrets(value: unknown): unknown {
  if (value === SENTINEL) return '';
  if (typeof value === 'string') return value.replace('//***@', '//');
  if (Array.isArray(value)) return value.map(clearStoredSecrets);
  if (value && typeof value === 'object') {
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, clearStoredSecrets(v)]));
  }
  return value;
}

type Obj = Record<string, unknown>;

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export interface Merged {
  value: Obj;
  /** Settings changed here and not by anyone else: kept. */
  mine: string[];
  /** Settings changed by someone else only: taken. */
  theirs: string[];
  /** Settings changed in both places differently: yours were kept. */
  clashes: string[];
}

/**
 * Three-way merge per top-level setting of a stream: `base` is what the form was opened with,
 * `mine` the edited form and `theirs` the latest stored version.
 */
export function mergeStream(base: Obj, mine: Obj, theirs: Obj): Merged {
  const out: Obj = {};
  const result: Merged = { value: out, mine: [], theirs: [], clashes: [] };
  const keys = new Set([...Object.keys(base), ...Object.keys(mine), ...Object.keys(theirs)]);
  for (const key of keys) {
    const b = base[key];
    const m = mine[key];
    const t = theirs[key];
    let pick: unknown;
    if (same(m, b)) {
      pick = t;
      if (!same(t, b)) result.theirs.push(key);
    } else if (same(t, b) || same(t, m)) {
      pick = m;
      result.mine.push(key);
    } else {
      pick = m;
      result.clashes.push(key);
    }
    if (pick !== undefined) out[key] = pick;
  }
  return result;
}

/** Pretty JSON with the keys sorted, so a different key order never shows as a change. */
export function stableJson(value: unknown, indent?: number): string {
  const sort = (v: unknown): unknown => {
    if (Array.isArray(v)) return v.map(sort);
    if (v && typeof v === 'object') {
      return Object.fromEntries(
        Object.entries(v as Obj)
          .sort(([a], [b]) => a.localeCompare(b))
          .map(([k, x]) => [k, sort(x)]),
      );
    }
    return v;
  };
  return JSON.stringify(sort(value), null, indent);
}

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

/**
 * Three-way merge that goes down into objects (a list or a scalar counts as one setting): two
 * people who changed different settings of the same section both keep their changes.
 */
export function mergeDeep(base: Obj, mine: Obj, theirs: Obj): Merged {
  const result: Merged = { value: {}, mine: [], theirs: [], clashes: [] };
  const pick = (b: unknown, m: unknown, t: unknown, path: string): unknown => {
    if (same(m, b)) {
      if (!same(t, b)) result.theirs.push(path);
      return t;
    }
    if (same(t, b) || same(t, m)) {
      result.mine.push(path);
      return m;
    }
    if (isObj(m) && isObj(t) && (isObj(b) || b === undefined)) {
      const out: Obj = {};
      const bb = isObj(b) ? b : {};
      for (const key of new Set([...Object.keys(bb), ...Object.keys(m), ...Object.keys(t)])) {
        const v = pick(bb[key], m[key], t[key], path === '' ? key : `${path}.${key}`);
        if (v !== undefined) out[key] = v;
      }
      return out;
    }
    result.clashes.push(path);
    return m;
  };
  result.value = (pick(base, mine, theirs, '') ?? {}) as Obj;
  return result;
}
