// The node page (Nodes plan, task 8): reading and writing the entry of a node in the config document,
// whatever spelling it is written in, and the small models its sections edit (the ceiling of what an
// upstream gives, the channels it takes by itself, the grant of a downstream, the dashboard access
// of any node). Pure functions of plain objects (no Svelte, no window), so the unit tests load this
// file on its own. A draft is a clone of the entry; nothing here touches the config that is read.

import type { NodeRow } from './api-types';
import { DEFAULT_SHARE, REDACTED, SHARES, idProblem, keyProblem, selectorOf, urlProblem } from './link.ts';

type Obj = Record<string, unknown>;

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);
const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

// ---- where the entry is written ---------------------------------------------------------------------

/** Where a spelling keeps its list: the section and the key. */
const LISTS: Record<string, [string | null, string]> = {
  nodes: [null, 'nodes'],
  'link.upstreams': ['link', 'upstreams'],
  'link.peers': ['link', 'peers'],
  'cluster.nodes': ['cluster', 'nodes'],
  'ui.servers': ['ui', 'servers'],
};

/** Whether an entry of a list is the one of `row`: a managed server of `ui.servers` is named by `name`, the rest by `id`. */
function same(entry: Obj, row: Pick<NodeRow, 'id' | 'relation' | 'spelling'>): boolean {
  if (row.spelling === 'ui.servers') return entry.name === row.id;
  if (row.spelling === 'nodes') return entry.id === row.id && entry.relation === row.relation;
  return entry.id === row.id;
}

/** The list that holds the entry of `row` and its index, or null when the config does not have it. */
function locate(config: Obj, row: Pick<NodeRow, 'id' | 'relation' | 'spelling'>): { list: Obj[]; at: number } | null {
  const where = LISTS[row.spelling];
  if (!where) return null;
  const parent = where[0] === null ? config : config[where[0]];
  const list = isObj(parent) ? parent[where[1]] : undefined;
  if (!Array.isArray(list)) return null;
  const at = (list as Obj[]).findIndex((e) => isObj(e) && same(e, row));
  return at < 0 ? null : { list: list as Obj[], at };
}

/** The entry of `row` as it is written in `config` (a clone), or null. */
export function readEntry(config: Obj, row: Pick<NodeRow, 'id' | 'relation' | 'spelling'>): Obj | null {
  const found = locate(config, row);
  return found ? clone(found.list[found.at]) : null;
}

/** The config with the entry of `row` replaced by `entry` at its own place; null when it is not there. The input is not changed. */
export function replaceEntry(config: Obj, row: Pick<NodeRow, 'id' | 'relation' | 'spelling'>, entry: Obj): Obj | null {
  const next = clone(config);
  const found = locate(next, row);
  if (!found) return null;
  found.list[found.at] = entry;
  return next;
}

// ---- what an upstream gives this server (the ceiling) ----------------------------------------------------

/** What happens to the archive of the channels of an upstream. */
export type Archive = 'relay' | 'copy' | 'off';

export interface Ceiling {
  meta: boolean;
  epg: boolean;
  preview: boolean;
  archive: Archive;
}

/** The ceiling an upstream entry writes: everything on and the archive as a copy is what an absent `mirror` means. */
export function ceilingOf(entry: Obj): Ceiling {
  const m = isObj(entry.mirror) ? entry.mirror : {};
  const dvr = m.dvr;
  return {
    meta: m.meta !== false,
    epg: m.epg !== false,
    preview: m.preview !== false,
    archive: dvr === 'proxy' ? 'relay' : dvr === 'off' ? 'off' : 'copy',
  };
}

/** The entry with `mirror` written for `c`: only what differs from "everything, archive copy" is written, and nothing at all when nothing differs. */
export function withCeiling(entry: Obj, c: Ceiling): Obj {
  const out = clone(entry);
  const m: Obj = {};
  if (c.archive === 'relay') m.dvr = 'proxy';
  else if (c.archive === 'off') m.dvr = 'off';
  if (!c.epg) m.epg = false;
  if (!c.meta) m.meta = false;
  if (!c.preview) m.preview = false;
  if (Object.keys(m).length > 0) out.mirror = m;
  else delete out.mirror;
  return out;
}

export const ARCHIVE_WORD: Record<Archive, string> = { relay: 'Relay', copy: 'Copy', off: 'Off' };
export const ARCHIVE_HINT: Record<Archive, string> = {
  relay: 'At most a relay: catch-up is passed on from the other server and this server keeps no archive of it.',
  copy: 'A copy may be kept: a channel that asks for a copy keeps one, the others relay it.',
  off: 'No catch-up from the other server.',
};

// ---- the channels an upstream gives this server by itself (take) -------------------------------------

export type TakeMode = 'none' | 'selection' | 'all';

export interface Selection {
  ids: string[];
  categories: string[];
  tags: string[];
}

export interface TakeState {
  mode: TakeMode;
  selection: Selection;
  exclude: Selection;
  failover: string[];
  /** The rule is on; off keeps it written but takes nothing. */
  enabled: boolean;
}

const selectionOf = (v: unknown): Selection => {
  const s = isObj(v) ? v : {};
  return { ids: strings(s.ids), categories: strings(s.categories), tags: strings(s.tags) };
};

const selectionObj = (s: Selection): Obj | undefined => selectorOf(s.ids, s.categories, s.tags);

/** Whether a selection names nothing (it would match nothing). */
export function emptySelection(s: Selection): boolean {
  return s.ids.length + s.categories.length + s.tags.length === 0;
}

export function takeOf(entry: Obj): TakeState {
  const t = isObj(entry.take) ? entry.take : null;
  if (!t) return { mode: 'none', selection: { ids: [], categories: [], tags: [] }, exclude: { ids: [], categories: [], tags: [] }, failover: [], enabled: true };
  const streams = t.streams;
  const mode: TakeMode = streams === undefined || streams === 'all' ? 'all' : isObj(streams) ? 'selection' : 'all';
  return { mode, selection: selectionOf(streams), exclude: selectionOf(t.exclude), failover: strings(t.failover), enabled: t.enabled !== false };
}

/** The entry with `take` written for `t`. The fields the page does not show (outputs, play, archive, on-demand, filter) stay as they were. */
export function withTake(entry: Obj, t: TakeState): Obj {
  const out = clone(entry);
  if (t.mode === 'none') {
    delete out.take;
    return out;
  }
  const take: Obj = isObj(out.take) ? out.take : {};
  if (t.mode === 'all') take.streams = 'all';
  else take.streams = selectionObj(t.selection) ?? {};
  const exclude = selectionObj(t.exclude);
  if (exclude) take.exclude = exclude;
  else delete take.exclude;
  if (t.failover.length > 0) take.failover = t.failover;
  else delete take.failover;
  if (t.enabled) delete take.enabled;
  else take.enabled = false;
  out.take = take;
  return out;
}

/** The sentence under the Channels choice of an upstream. */
export function takeWords(t: TakeState): string {
  if (t.mode === 'none') return 'Nothing is added by itself. You add the channels you want from the other server.';
  if (t.mode === 'all') return 'Every channel that server offers this server, also the ones it adds later.';
  return emptySelection(t.selection) ? 'Name at least one id, category or tag.' : 'Every channel of that server that matches an id, a category or a tag.';
}

// ---- what a downstream may take (the grant) -----------------------------------------------------------------

export type See = 'linked' | 'selection' | 'all';

export interface Grant {
  see: See;
  selection: Selection;
  share: string[];
  allow: string[];
  maxStreams: number;
}

export const DEFAULT_MAX_STREAMS = 1000;

export function grantOf(entry: Obj): Grant {
  const s = entry.streams;
  const see: See = s === 'all' ? 'all' : isObj(s) ? 'selection' : 'linked';
  return {
    see,
    selection: selectionOf(s),
    share: Array.isArray(entry.share) ? strings(entry.share) : [...DEFAULT_SHARE],
    allow: strings(entry.allow),
    maxStreams: typeof entry.max_streams === 'number' ? entry.max_streams : DEFAULT_MAX_STREAMS,
  };
}

/** The entry with the grant written for `g`: defaults are left out. */
export function withGrant(entry: Obj, g: Grant): Obj {
  const out = clone(entry);
  if (g.see === 'linked') delete out.streams;
  else if (g.see === 'all') out.streams = 'all';
  else out.streams = selectionObj(g.selection) ?? {};
  const ordered = SHARES.filter((s) => g.share.includes(s));
  const isDefault = ordered.length === DEFAULT_SHARE.length && ordered.every((s, i) => s === DEFAULT_SHARE[i]);
  if (isDefault) delete out.share;
  else out.share = ordered;
  if (g.allow.length > 0) out.allow = g.allow;
  else delete out.allow;
  if (g.maxStreams === DEFAULT_MAX_STREAMS) delete out.max_streams;
  else out.max_streams = g.maxStreams;
  return out;
}

// ---- dashboard access (manage) ---------------------------------------------------------------------------------

/** How the token of a node is held in the draft: stored (`***`), left out, or typed. */
export type TokenState = { kind: 'none' } | { kind: 'stored' } | { kind: 'typed'; value: string };

export interface Access {
  on: boolean;
  url: string;
  name: string;
  token: TokenState;
}

const tokenOf = (v: unknown): TokenState => {
  if (typeof v !== 'string' || v === '') return { kind: 'none' };
  return v === REDACTED ? { kind: 'stored' } : { kind: 'typed', value: v };
};

/**
 * The dashboard access of an entry. A managed server is nothing else: its address, token and name sit
 * on the entry itself and it is always on. Every other relation has it in `manage`.
 */
export function accessOf(entry: Obj, relation: string): Access {
  if (relation === 'managed') {
    return { on: true, url: typeof entry.url === 'string' ? entry.url : '', name: typeof entry.name === 'string' ? entry.name : '', token: tokenOf(entry.token) };
  }
  const m = isObj(entry.manage) ? entry.manage : null;
  return {
    on: m !== null,
    url: typeof m?.url === 'string' ? m.url : '',
    name: typeof m?.name === 'string' ? m.name : '',
    token: tokenOf(m?.token),
  };
}

const tokenValue = (t: TokenState): string | undefined => (t.kind === 'stored' ? REDACTED : t.kind === 'typed' && t.value !== '' ? t.value : undefined);

/** The entry with the dashboard access written for `a`. A managed server keeps its address and token on the entry. */
export function withAccess(entry: Obj, relation: string, a: Access): Obj {
  const out = clone(entry);
  const token = tokenValue(a.token);
  if (relation === 'managed') {
    out.url = a.url.trim();
    if (a.name.trim() !== '') out.name = a.name.trim();
    else delete out.name;
    if (token !== undefined) out.token = token;
    else delete out.token;
    return out;
  }
  if (!a.on) {
    delete out.manage;
    return out;
  }
  const m: Obj = {};
  if (a.url.trim() !== '') m.url = a.url.trim();
  if (a.name.trim() !== '') m.name = a.name.trim();
  if (token !== undefined) m.token = token;
  out.manage = m;
  return out;
}

/** The problem with the address of dashboard access, or null. */
export function accessProblem(a: Access, relation: string): string | null {
  if (!a.on) return null;
  const url = a.url.trim();
  // A neighbor falls back on its `api_url`; every other relation has nowhere else to take it from.
  if (url === '') return relation === 'neighbor' ? null : 'Enter the address of the other dashboard.';
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return 'This is not an address. Use https://host:port.';
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return 'Use an http:// or https:// address.';
  return null;
}

// ---- neighbors ----------------------------------------------------------------------------------------------------

export interface Capacity {
  cpu: number | null;
  dvr_gb: number | null;
  mbps_in: number | null;
  mbps_out: number | null;
  sessions: number | null;
}

export const CAPACITY_KEYS = ['cpu', 'dvr_gb', 'mbps_in', 'mbps_out', 'sessions'] as const;

export function capacityOf(entry: Obj): Capacity {
  const c = isObj(entry.capacity) ? entry.capacity : {};
  const n = (k: string): number | null => (typeof c[k] === 'number' ? (c[k] as number) : null);
  return { cpu: n('cpu'), dvr_gb: n('dvr_gb'), mbps_in: n('mbps_in'), mbps_out: n('mbps_out'), sessions: n('sessions') };
}

/** The entry with `capacity` written: only the declared limits; nothing when none is declared. */
export function withCapacity(entry: Obj, c: Capacity): Obj {
  const out = clone(entry);
  const cap: Obj = {};
  for (const k of CAPACITY_KEYS) if (c[k] !== null && c[k] !== undefined && Number.isFinite(c[k])) cap[k] = c[k];
  if (Object.keys(cap).length > 0) out.capacity = cap;
  else delete out.capacity;
  return out;
}

// ---- changes ----------------------------------------------------------------------------------------------------------

/** The top-level keys whose value differs between the entry as stored and the draft: what the bar counts as changes. */
export function changedKeys(stored: Obj, draft: Obj): string[] {
  const keys = new Set([...Object.keys(stored), ...Object.keys(draft)]);
  return [...keys].filter((k) => JSON.stringify(stored[k] ?? null) !== JSON.stringify(draft[k] ?? null)).sort();
}

/** The line a node page shows about the unsaved changes. */
export function changeWords(n: number): string {
  return `${n} unsaved ${n === 1 ? 'change' : 'changes'}`;
}

// ---- words ----------------------------------------------------------------------------------------------------------------

/** What a selection matches, in words: "2 ids, 1 category". */
export function selectionWords(s: Selection): string {
  const parts: string[] = [];
  if (s.ids.length) parts.push(`${s.ids.length} ${s.ids.length === 1 ? 'id' : 'ids'}`);
  if (s.categories.length) parts.push(`${s.categories.length} ${s.categories.length === 1 ? 'category' : 'categories'}`);
  if (s.tags.length) parts.push(`${s.tags.length} ${s.tags.length === 1 ? 'tag' : 'tags'}`);
  return parts.length > 0 ? parts.join(', ') : 'nothing';
}

/** The channels a selection matches among `channels` (id, category, tags), for the live count under a selection. */
export function matchCount(s: Selection, channels: { id: string; category?: string | null; tags?: string[] | null }[]): number {
  if (emptySelection(s)) return 0;
  return channels.filter(
    (c) => s.ids.includes(c.id) || (!!c.category && s.categories.includes(c.category)) || (c.tags ?? []).some((t) => s.tags.includes(t)),
  ).length;
}

// ---- what blocks a save --------------------------------------------------------------------------------------

/** The problems of the connection of an upstream entry, by field; empty when there are none. */
export function upstreamProblems(entry: Obj): Record<string, string> {
  const out: Record<string, string> = {};
  const url = urlProblem(typeof entry.url === 'string' ? entry.url.trim() : '', entry.allow_plaintext === true);
  if (url) out.url = url;
  const peer = typeof entry.peer === 'string' ? entry.peer.trim() : '';
  const peerBad = peer === '' ? 'Enter the peer id this server has at the other server.' : idProblem(peer, [], 'peer id');
  if (peerBad) out.peer = peerBad;
  const key = keyProblem(typeof entry.key === 'string' ? entry.key : '');
  if (key) out.key = key;
  const previous = typeof entry.previous_key === 'string' && entry.previous_key !== REDACTED && entry.previous_key !== '' ? keyProblem(entry.previous_key) : null;
  if (previous) out.previous_key = previous;
  const take = takeOf(entry);
  if (take.mode === 'selection' && emptySelection(take.selection)) out.take = 'Name at least one id, category or tag, or take all channels.';
  return out;
}

/** The problems of the grant and key of a downstream entry, by field. */
export function downstreamProblems(entry: Obj): Record<string, string> {
  const out: Record<string, string> = {};
  const key = keyProblem(typeof entry.key === 'string' ? entry.key : '');
  if (key) out.key = key;
  const previous = typeof entry.previous_key === 'string' && entry.previous_key !== REDACTED && entry.previous_key !== '' ? keyProblem(entry.previous_key) : null;
  if (previous) out.previous_key = previous;
  const grant = grantOf(entry);
  if (grant.see === 'selection' && emptySelection(grant.selection)) out.streams = 'Name at least one stream, category or tag.';
  if (grant.share.length === 0) out.share = 'Share at least one thing.';
  return out;
}

/** The problems of the address of a neighbor entry, by field. */
export function neighborProblems(entry: Obj): Record<string, string> {
  const out: Record<string, string> = {};
  const url = typeof entry.url === 'string' ? entry.url.trim() : '';
  if (url === '') out.url = 'Enter the cluster address of the node.';
  else {
    try {
      const u = new URL(url);
      if (u.protocol !== 'https:' && u.protocol !== 'http:') out.url = 'Use an http:// or https:// address.';
    } catch {
      out.url = 'This is not an address. Use https://host:port.';
    }
  }
  return out;
}
