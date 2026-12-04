// SRT bonding (docs/srt-bonding.md): several network paths in one SRT connection. With bonding the
// `paths` list takes the place of the top-level `host`, `port` and `interface` of an SRT input or
// output. These helpers move those three settings into the paths and back, so switching bonding on
// or off never loses what the person typed, and word the live state of a path.

type Obj = Record<string, unknown>;

export type BondingMode = 'broadcast' | 'backup';

/** The fewest paths bonding takes, and the most. */
export const MIN_PATHS = 2;
export const MAX_PATHS = 8;

/** What each mode does, one short line each (shown under the segmented control). */
export const BONDING_HELP: Record<BondingMode, string> = {
  broadcast: 'Every packet goes over every path, so a path can fail without a gap. Two paths take twice the bandwidth.',
  backup: 'One path carries the stream; a standby path takes over when it fails.',
};

/** The mode of an item, or undefined when it is not bonded. */
export function bondingOf(item: Obj | null | undefined): BondingMode | undefined {
  const b = item?.bonding;
  return b === 'broadcast' || b === 'backup' ? b : undefined;
}

/** The paths of an item (an empty list when it has none). */
export function pathsOf(item: Obj | null | undefined): Obj[] {
  return Array.isArray(item?.paths) ? (item.paths as Obj[]) : [];
}

/** Whether the weight of a path means anything: backup bonding on a caller. */
export function usesWeight(item: Obj | null | undefined): boolean {
  return bondingOf(item) === 'backup' && item?.mode !== 'listener';
}

const present = (v: unknown) => v !== undefined && v !== null && v !== '';

/** Moves `host`, `port` and `interface` of an item into a new path (keys that are not set stay out). */
function takeAddress(item: Obj): Obj {
  const path: Obj = {};
  for (const k of ['host', 'port', 'interface']) {
    if (present(item[k])) path[k] = item[k];
    delete item[k];
  }
  return path;
}

/** A blank second path: the port of the first (the common case is one port on two networks). */
function blankLike(first: Obj): Obj {
  return typeof first.port === 'number' ? { port: first.port } : {};
}

/**
 * Switches bonding on or changes its mode. Turning it on moves the address of the item into the
 * first path and adds a blank second one. A weight is dropped when the new mode does not use it.
 */
export function setBonding(item: Obj, mode: BondingMode): void {
  if (bondingOf(item) === undefined) {
    const first = takeAddress(item);
    item.paths = pathsOf(item).length >= MIN_PATHS ? pathsOf(item) : [first, blankLike(first)];
  }
  item.bonding = mode;
  if (!usesWeight(item)) for (const p of pathsOf(item)) delete p.weight;
}

/** Switches bonding off: the first path becomes the address of the item again, the rest is dropped. */
export function clearBonding(item: Obj): void {
  const first = pathsOf(item)[0] ?? {};
  delete item.bonding;
  delete item.paths;
  for (const k of ['host', 'port', 'interface']) if (present(first[k])) item[k] = first[k];
}

/** Adds a blank path (up to the maximum). */
export function addPath(item: Obj): void {
  const paths = pathsOf(item);
  if (paths.length >= MAX_PATHS) return;
  item.paths = [...paths, blankLike(paths[0] ?? {})];
}

/** Removes a path (never below the minimum). */
export function removePath(item: Obj, index: number): void {
  const paths = pathsOf(item);
  if (paths.length <= MIN_PATHS) return;
  item.paths = paths.filter((_, i) => i !== index);
}

/** Sets or clears one setting of a path: text, or a number for `port` and `weight`. */
export function setPathField(path: Obj, key: 'host' | 'interface' | 'port' | 'weight', raw: string): void {
  const text = raw.trim();
  if (text === '') {
    delete path[key];
    return;
  }
  if (key === 'port' || key === 'weight') {
    const n = Number.parseInt(text, 10);
    if (Number.isFinite(n) && n >= 0) path[key] = n;
    else delete path[key];
  } else path[key] = text;
}

/** The mode in words. */
export function bondingModeWord(mode: string): string {
  return mode === 'broadcast' ? 'Broadcast' : mode === 'backup' ? 'Backup' : mode;
}

/** The state of a path in words. */
export function pathStateWord(state: string): string {
  switch (state) {
    case 'active':
      return 'Active';
    case 'standby':
      return 'Standby';
    case 'connecting':
      return 'Connecting';
    case 'broken':
      return 'Broken';
    case 'down':
      return 'Down';
    default:
      return state;
  }
}

/** The tone of a path state: `ok` carries or can carry the stream, `warn` is on its way, `bad` is lost, `idle` is quiet. */
export function pathStateTone(state: string): 'ok' | 'warn' | 'bad' | 'idle' {
  if (state === 'active') return 'ok';
  if (state === 'connecting') return 'warn';
  if (state === 'broken') return 'bad';
  return 'idle';
}

/** A round-trip time in microseconds as "12.4 ms" ("-" when unknown). */
export function rttText(us: number | null | undefined): string {
  if (us === null || us === undefined) return '-';
  const ms = us / 1000;
  return `${ms >= 100 ? ms.toFixed(0) : ms.toFixed(1)} ms`;
}

/** A rate in kbit/s as "850 kbit/s" or "4.20 Mbit/s". */
export function kbpsText(kbps: number): string {
  if (kbps >= 1000) return `${(kbps / 1000).toFixed(2)} Mbit/s`;
  return `${Math.round(kbps)} kbit/s`;
}
