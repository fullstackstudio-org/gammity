// The tuners found on this machine (`GET /adapters/devices`) as the adapter form shows them: who
// uses each, which card it sits on, recent driver errors, and what an adapter of the config writes
// to name it. A multi-tuner card lists all its adapters under one sysfs path, so `device_path`
// alone does not tell them apart: the form writes `device_index` with it.
//
// No imports: the unit tests load this file directly.

type Obj = Record<string, unknown>;

/** The fields of a detected tuner this file reads (a subset of `AdapterDevice`). */
export interface PickDevice {
  adapter: number;
  frontend: number;
  name: string;
  systems: string[];
  accessible: boolean;
  access_error?: string | null;
  device_path?: string | null;
  device_index?: number | null;
  card_adapters?: number;
  used_by?: string | null;
  also_wanted_by?: string[];
  held_by?: string[];
  last_error?: string | null;
  last_error_ms?: number | null;
}

/** How an adapter of the config names its tuner. */
export interface DeviceFields {
  adapter?: number;
  frontend?: number;
  device_path?: string;
  device_index?: number;
}

export type DeviceState = 'free' | 'mine' | 'used' | 'process' | 'denied';

/** Who has a tuner, seen from the adapter `self` (null while creating one). */
export function deviceState(d: PickDevice, self: string | null): DeviceState {
  if (!d.accessible) return 'denied';
  if (d.used_by && d.used_by !== self) return 'used';
  if ((d.held_by ?? []).length > 0) return 'process';
  if (d.used_by && d.used_by === self) return 'mine';
  return 'free';
}

/** One short line: `Free`, `Used by dvbc-1`, `In use by tvheadend (812)`, `Not accessible`. */
export function deviceStateText(d: PickDevice, self: string | null): string {
  switch (deviceState(d, self)) {
    case 'denied':
      return 'Not accessible';
    case 'used':
      return `Used by ${d.used_by}`;
    case 'process':
      return `In use by ${(d.held_by ?? []).join(', ')}`;
    case 'mine':
      return 'This adapter';
    default:
      return 'Free';
  }
}

/** Whether a tuner can be given to a new adapter without taking it from someone. */
export function isFree(d: PickDevice, self: string | null = null): boolean {
  const st = deviceState(d, self);
  return st === 'free' || st === 'mine';
}

/** `0000:08:00.0` from `/sys/devices/pci0000:00/0000:00:1c.4/0000:08:00.0`: the card, briefly. */
export function cardName(path: string | null | undefined): string | null {
  if (!path) return null;
  const parts = path.split('/').filter((p) => p !== '');
  return parts.length > 0 ? parts[parts.length - 1] : null;
}

/** `Card 0000:08:00.0, tuner 3 of 8` for a multi-tuner card; null for a card with one tuner. */
export function cardLabel(d: PickDevice): string | null {
  const count = d.card_adapters ?? 1;
  const card = cardName(d.device_path);
  if (!card || count <= 1 || d.device_index == null) return null;
  return `Card ${card}, tuner ${d.device_index + 1} of ${count}`;
}

/** The last driver error of a tuner when it is recent (default: the last 24 hours). */
export function recentError(d: PickDevice, now: number, windowMs = 24 * 3600_000): { message: string; ago: number } | null {
  if (!d.last_error || d.last_error_ms == null) return null;
  const ago = now - d.last_error_ms;
  if (ago > windowMs) return null;
  return { message: d.last_error, ago: Math.max(0, ago) };
}

/**
 * What an adapter writes to name tuner `d`: the numbers, and the card path with the tuner's place
 * on the card when the card is known (the numbers of a USB card change between boots; the place of a
 * tuner on its card does not).
 */
export function deviceFields(d: PickDevice): DeviceFields {
  const out: DeviceFields = { adapter: d.adapter };
  if (d.frontend !== 0) out.frontend = d.frontend;
  if (d.device_path) {
    out.device_path = d.device_path;
    if (d.device_index != null) out.device_index = d.device_index;
  }
  return out;
}

/** Whether the config of an adapter names tuner `d` (the way the server resolves it). */
export function namesDevice(cfg: DeviceFields, d: PickDevice): boolean {
  const frontend = cfg.frontend ?? 0;
  if (d.frontend !== frontend) return false;
  if (cfg.device_path) {
    if (d.device_path !== cfg.device_path) return false;
    if (cfg.device_index != null) return d.device_index === cfg.device_index;
    return (d.card_adapters ?? 1) <= 1 || d.adapter === (cfg.adapter ?? 0);
  }
  return d.adapter === (cfg.adapter ?? 0);
}

/** Groups tuners by card, in adapter order: one group per multi-tuner card, single tuners alone. */
export function byCard<T extends PickDevice>(devices: T[]): { key: string; card: string | null; devices: T[] }[] {
  const groups: { key: string; card: string | null; devices: T[] }[] = [];
  const index = new Map<string, number>();
  for (const d of [...devices].sort((a, b) => a.adapter - b.adapter || a.frontend - b.frontend)) {
    const multi = (d.card_adapters ?? 1) > 1 && !!d.device_path;
    const key = multi ? `card:${d.device_path}` : `dev:${d.adapter}/${d.frontend}`;
    const at = index.get(key);
    if (at === undefined) {
      index.set(key, groups.length);
      groups.push({ key, card: multi ? cardName(d.device_path) : null, devices: [d] });
    } else {
      groups[at].devices.push(d);
    }
  }
  return groups;
}

/**
 * The id a new adapter starts with, from its delivery system and frequency: `dvbc-346`,
 * `dvbt2-498`, `dvbs2-11778v`. It follows the choices in the form until the id is typed by hand.
 */
export function adapterIdBase(draft: Obj): string {
  if (draft.type === 'ci') return 'ci';
  const tune = (draft.tune ?? {}) as Obj;
  const system = typeof tune.system === 'string' && tune.system !== '' ? tune.system : 'adapter';
  const f = tune.frequency_mhz;
  if (typeof f !== 'number' || !Number.isFinite(f) || f <= 0) return system;
  const freq = String(Math.round(f * 1000) / 1000).replace('.', '-');
  const pol = typeof tune.polarization === 'string' && (system === 'dvbs' || system === 'dvbs2') ? tune.polarization : '';
  return `${system}-${freq}${pol}`;
}
