// What the dashboard reads from and checks of the multiplexes in the config: the per-multiplex
// settings the live rows do not carry, the tabs of the editor, and the checks the form can make
// before the server does (duplicate service ids and logical channel numbers).

import type { Issue } from './schema';
import type { CfgOutput } from './streamcfg';

export interface CfgMuxService {
  stream: string;
  pnr?: number;
  service_id: number;
  lcn?: number;
  visible?: boolean;
  name?: string;
  provider?: string;
  type?: number;
  pid_base?: number;
  eit?: string;
}

export interface CfgDelivery {
  type: string;
  [key: string]: unknown;
}

export interface CfgMux {
  id: string;
  name?: string;
  enabled?: boolean;
  tsid: number;
  onid: number;
  network_id?: number;
  network_name?: string;
  bitrate_kbps: number;
  delay_ms?: number;
  nit?: { mode?: string; scope?: string; lcn?: string; delivery?: CfgDelivery; [key: string]: unknown };
  services: CfgMuxService[];
  outputs?: CfgOutput[];
  [key: string]: unknown;
}

/** The `multiplexes` of a `GET /config` body, by id. */
export function muxesOf(config: unknown): Record<string, CfgMux> {
  const out: Record<string, CfgMux> = {};
  const list = (config as { multiplexes?: unknown } | null)?.multiplexes;
  if (!Array.isArray(list)) return out;
  for (const m of list as CfgMux[]) {
    if (m && typeof m.id === 'string') out[m.id] = { ...m, services: m.services ?? [] };
  }
  return out;
}

/** The multiplexes that carry a service of `stream`, with the service ids. */
export function usedIn(muxes: Record<string, CfgMux>, stream: string): { id: string; name: string; serviceId: number }[] {
  const out: { id: string; name: string; serviceId: number }[] = [];
  for (const m of Object.values(muxes)) {
    for (const s of m.services) {
      if (s.stream === stream) out.push({ id: m.id, name: m.name ?? m.id, serviceId: s.service_id });
    }
  }
  return out;
}

export type MuxTabKey = 'general' | 'services' | 'nit' | 'outputs' | 'access';

export const MUX_TABS: { key: MuxTabKey; label: string; prefix: string[] }[] = [
  { key: 'general', label: 'General', prefix: [] },
  { key: 'services', label: 'Services', prefix: ['services'] },
  { key: 'nit', label: 'NIT and time', prefix: ['network_id', 'network_name', 'nit', 'eit', 'time', 'si', 'charset'] },
  { key: 'outputs', label: 'Outputs', prefix: ['outputs'] },
  { key: 'access', label: 'Access', prefix: ['play'] },
];

/** The tab that shows the setting at `path`. */
export function muxTabOf(path: string): MuxTabKey {
  const head = path.split(/[.[]/)[0];
  return MUX_TABS.find((t) => t.prefix.includes(head))?.key ?? 'general';
}

/** Drops the `multiplexes[n].` prefix the server paths of a multiplex route carry. */
export function multiplexRelative(path: string): string {
  return path.replace(/^multiplexes\[\d+\]\.?/, '');
}

/** The value a new delivery system descriptor starts with. */
export function newDelivery(type: string): CfgDelivery | undefined {
  switch (type) {
    case 'dvb_c':
      return { type, frequency_khz: 306000, symbol_rate_kbd: 6900 };
    case 'dvb_s':
    case 'dvb_s2':
      return { type, frequency_khz: 11000000, orbital_position: 19.2, symbol_rate_kbd: 27500 };
    case 'dvb_t':
      return { type, frequency_khz: 474000, bandwidth_mhz: 8 };
    default:
      return undefined;
  }
}

/** The first free `service_id` at or above 101 that no service of the draft uses. */
export function nextServiceId(services: Pick<CfgMuxService, 'service_id'>[]): number {
  const taken = new Set(services.map((s) => s.service_id));
  let id = 101;
  while (taken.has(id)) id += 1;
  return id;
}

/** The first free logical channel number at or above 1, over the draft and the rest of its network. */
export function nextLcn(taken: number[]): number {
  const used = new Set(taken);
  let n = 1;
  while (used.has(n)) n += 1;
  return n;
}

/**
 * Checks of the services of a draft that need more than the schema: a service id, a stream with
 * its program and a logical channel number can each be used once, and a logical channel number is
 * unique in the whole network (every multiplex with the same `network_id`).
 */
export function serviceIssues(draft: Partial<CfgMux>, others: CfgMux[]): Issue[] {
  const out: Issue[] = [];
  const services = draft.services ?? [];
  const ids = new Map<number, number>();
  const pairs = new Map<string, number>();
  const lcns = new Map<number, number>();
  services.forEach((s, i) => {
    const at = `services[${i}]`;
    if (typeof s.service_id === 'number') {
      const first = ids.get(s.service_id);
      if (first === undefined) ids.set(s.service_id, i);
      else out.push({ path: `${at}.service_id`, message: `Service ID ${s.service_id} is already used by service ${first + 1}.` });
    }
    if (s.stream) {
      const key = `${s.stream}/${s.pnr ?? ''}`;
      const first = pairs.get(key);
      if (first === undefined) pairs.set(key, i);
      else {
        out.push({
          path: `${at}.stream`,
          message: `This stream${s.pnr === undefined ? '' : ` and program ${s.pnr}`} is already service ${first + 1} of this multiplex.`,
        });
      }
    }
    if (typeof s.lcn === 'number') {
      const first = lcns.get(s.lcn);
      if (first === undefined) lcns.set(s.lcn, i);
      else out.push({ path: `${at}.lcn`, message: `Channel number ${s.lcn} is already used by service ${first + 1}.` });
    }
  });
  const network = draft.network_id;
  if (network !== undefined && network !== null) {
    const elsewhere = new Map<number, string>();
    for (const m of others) {
      if (m.id === draft.id || m.network_id !== network) continue;
      for (const s of m.services) if (typeof s.lcn === 'number') elsewhere.set(s.lcn, m.name ?? m.id);
    }
    services.forEach((s, i) => {
      const owner = typeof s.lcn === 'number' ? elsewhere.get(s.lcn) : undefined;
      if (owner) out.push({ path: `services[${i}].lcn`, message: `Channel number ${s.lcn} is already used in multiplex ${owner} of the same network.` });
    });
  }
  return out;
}

/** The network settings the NIT needs while it is generated. */
export function networkIssues(draft: Partial<CfgMux>): Issue[] {
  if (draft.nit?.mode === 'off') return [];
  const out: Issue[] = [];
  if (draft.network_id === undefined || draft.network_id === null) {
    out.push({ path: 'network_id', message: 'Needed while the NIT is generated. Enter a network ID, or turn the NIT off.' });
  }
  if (!draft.network_name) {
    out.push({ path: 'network_name', message: 'Needed while the NIT is generated. Enter a network name, or turn the NIT off.' });
  }
  return out;
}

/** Channel numbers taken in the network of a draft by the other multiplexes. */
export function networkLcns(draft: Partial<CfgMux>, others: CfgMux[]): number[] {
  const out: number[] = [];
  for (const m of others) {
    if (m.id === draft.id || draft.network_id === undefined || m.network_id !== draft.network_id) continue;
    for (const s of m.services) if (typeof s.lcn === 'number') out.push(s.lcn);
  }
  return out;
}
