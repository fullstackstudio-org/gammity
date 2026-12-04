// The row model of the Nodes list: one `NodeRow` per entry of `GET /nodes`, grouped so a server that is
// both an upstream and a downstream is one row with two badges, then turned into the words, state and
// facts the list shows. Pure functions of the API answer (no Svelte, no window), so the unit tests
// load this file on its own.

import type { NodeRow, NodesLegacy, NodesOverview, ServerOverview } from './api-types';
import { bytes, duration, int } from './format.ts';
import { loadBars, skewWord, type LoadBar } from './cluster.ts';
import type { MarkState } from './components/StatusMark.svelte';

export type Relation = 'upstream' | 'downstream' | 'neighbor' | 'managed';

/** Relations in the order the list shows them. */
export const RELATIONS: Relation[] = ['neighbor', 'upstream', 'downstream', 'managed'];

/** The relation in words, as the dashboard names it everywhere. */
export const RELATION_WORD: Record<Relation, string> = {
  upstream: 'Upstream',
  downstream: 'Downstream',
  neighbor: 'Neighbor',
  managed: 'Managed',
};

/** What each relation means, in one line (the filter chips and the empty state use it as a title). */
export const RELATION_HINT: Record<Relation, string> = {
  upstream: 'This server takes channels from it',
  downstream: 'It takes channels from this server',
  neighbor: 'Same cluster: they share work and settings',
  managed: 'Only opened from this dashboard',
};

/** The icon of a relation (names of `Icon.svelte`): data comes in, is broadcast out, a cluster, a dashboard. */
export const RELATION_ICON: Record<Relation, string> = {
  upstream: 'download',
  downstream: 'radio-tower',
  neighbor: 'cluster',
  managed: 'system',
};

const isRelation = (v: string): v is Relation => (RELATIONS as string[]).includes(v);

/** One row of the list: the entries of one server (one, or two for a mutual link). */
export interface NodeGroup {
  /** Stable key for the list. */
  key: string;
  id: string;
  /** The entries, in `RELATIONS` order. */
  rows: NodeRow[];
}

/** Sorts the neighbors first (this server on top), then upstreams, downstreams and managed servers; by id inside. */
function rank(row: NodeRow): number {
  if (row.this_server) return -1;
  const at = RELATIONS.indexOf(row.relation as Relation);
  return at < 0 ? RELATIONS.length : at;
}

/**
 * Groups the rows of `GET /nodes`. An `upstream` and a `downstream` entry with the same id are one
 * group (the mutual link); every other row stands alone, even when the id of a managed server
 * happens to equal one of a link entry.
 */
export function groupRows(rows: NodeRow[]): NodeGroup[] {
  const groups: NodeGroup[] = [];
  const mutual = new Map<string, NodeGroup>();
  for (const row of rows) {
    if (row.relation === 'upstream' || row.relation === 'downstream') {
      const found = mutual.get(row.id);
      if (found) {
        found.rows.push(row);
        continue;
      }
      const group: NodeGroup = { key: `link:${row.id}`, id: row.id, rows: [row] };
      mutual.set(row.id, group);
      groups.push(group);
    } else {
      groups.push({ key: `${row.relation}:${row.id}`, id: row.id, rows: [row] });
    }
  }
  for (const g of groups) g.rows.sort((a, b) => RELATIONS.indexOf(a.relation as Relation) - RELATIONS.indexOf(b.relation as Relation));
  return groups.sort((a, b) => rank(a.rows[0]) - rank(b.rows[0]) || a.id.localeCompare(b.id));
}

/** The relations a group has (a mutual link has two). */
export function relationsOf(group: NodeGroup): Relation[] {
  return group.rows.map((r) => r.relation).filter(isRelation);
}

/** Whether a group is shown under a relation filter (null: all). */
export function inFilter(group: NodeGroup, filter: Relation | null): boolean {
  return filter === null || relationsOf(group).includes(filter);
}

/** How many rows each relation chip counts; a mutual link counts under both. */
export function chipCounts(groups: NodeGroup[]): Record<Relation, number> {
  const counts: Record<Relation, number> = { upstream: 0, downstream: 0, neighbor: 0, managed: 0 };
  for (const g of groups) for (const r of relationsOf(g)) counts[r] += 1;
  return counts;
}

// ---- state --------------------------------------------------------------------------------------

/** State of a row as the list shows it: the mark (shape), the word and the reason, when there is one. */
export interface RowState {
  mark: MarkState;
  word: string;
  reason: string | null;
  /** Needs attention: the row is in a state an operator should look at. */
  bad: boolean;
}

const channels = (n: number) => `${int(n)} ${n === 1 ? 'channel' : 'channels'}`;

function upstreamState(row: NodeRow): RowState {
  const live = row.live.kind === 'upstream' ? row.live : null;
  const pulls = live?.pulls ?? 0;
  switch (row.state) {
    case 'up':
      return { mark: 'onair', word: pulls > 0 ? `Pulling ${channels(pulls)}` : 'Connected', reason: null, bad: false };
    case 'connecting':
      return { mark: 'starting', word: 'Connecting', reason: row.state_reason ?? null, bad: false };
    case 'unauthorized':
      return { mark: 'error', word: 'Key refused', reason: row.state_reason ?? null, bad: true };
    case 'incompatible':
      return { mark: 'error', word: 'Incompatible version', reason: row.state_reason ?? null, bad: true };
    case 'disabled':
      return { mark: 'off', word: 'Turned off', reason: null, bad: false };
    default:
      return { mark: 'error', word: 'Unreachable', reason: row.state_reason ?? null, bad: true };
  }
}

function downstreamState(row: NodeRow): RowState {
  const live = row.live.kind === 'downstream' ? row.live : null;
  switch (row.state) {
    case 'active':
      return { mark: 'onair', word: `Pulling ${channels(live?.sessions ?? 0)}`, reason: null, bad: false };
    case 'idle':
      return { mark: 'idle', word: 'Not pulling', reason: null, bad: false };
    case 'unusable':
      return { mark: 'error', word: 'Key unusable', reason: row.state_reason ?? null, bad: true };
    case 'disabled':
      return { mark: 'off', word: 'Turned off', reason: null, bad: false };
    default:
      return { mark: 'idle', word: 'Not pulling', reason: row.state_reason ?? null, bad: false };
  }
}

/** Whether the neighbor is moving its work away (the drain flag, or the maintenance the cluster reports). */
export function inMaintenance(row: NodeRow): boolean {
  if (row.live.kind !== 'neighbor') return false;
  return row.live.maintenance?.active === true || row.state === 'draining';
}

function neighborState(row: NodeRow): RowState {
  const live = row.live.kind === 'neighbor' ? row.live : null;
  if (row.this_server) return { mark: 'onair', word: 'This server', reason: null, bad: false };
  if (inMaintenance(row)) {
    const m = live?.maintenance;
    const total = m?.streams ?? 0;
    return {
      mark: 'degraded',
      word: total > 0 ? `Maintenance: moved ${m?.moved ?? 0} of ${total}` : 'Maintenance',
      reason: null,
      bad: false,
    };
  }
  switch (row.state) {
    case 'up':
      if (live?.shared === false) return { mark: 'degraded', word: 'Out of sync', reason: 'It refused the newest shared configuration and runs its last good one.', bad: true };
      return { mark: 'onair', word: live?.shared === true ? 'In sync' : 'Up', reason: null, bad: false };
    case 'suspect':
      return { mark: 'degraded', word: 'Not answering', reason: row.state_reason ?? null, bad: true };
    case 'unauthorized':
      return { mark: 'error', word: 'Key refused', reason: row.state_reason ?? null, bad: true };
    case 'incompatible':
      return { mark: 'error', word: 'Incompatible version', reason: row.state_reason ?? null, bad: true };
    case 'unavailable':
      return { mark: 'off', word: 'No cluster section', reason: row.state_reason ?? 'Restart after joining so the cluster section takes effect.', bad: false };
    default:
      return { mark: 'error', word: 'Down', reason: row.state_reason ?? null, bad: true };
  }
}

function managedState(row: NodeRow): RowState {
  switch (row.state) {
    case 'up':
      return { mark: 'onair', word: 'Reachable', reason: null, bad: false };
    case 'unreachable':
      return { mark: 'error', word: 'Unreachable', reason: row.state_reason ?? null, bad: true };
    default:
      return { mark: 'starting', word: 'Checking', reason: null, bad: false };
  }
}

/** The state of one entry in words. */
export function rowState(row: NodeRow): RowState {
  switch (row.relation) {
    case 'upstream':
      return upstreamState(row);
    case 'downstream':
      return downstreamState(row);
    case 'neighbor':
      return neighborState(row);
    default:
      return managedState(row);
  }
}

// ---- the muted line of live facts ----------------------------------------------------------------

/** The facts under a row: what flows, clock skew, how long it has been up and its version; short words, in this order. */
export function factsOf(row: NodeRow, summary?: ServerOverview | null): string[] {
  const facts: string[] = [];
  const live = row.live;
  if (live.kind === 'upstream') {
    if (live.streams > 0) facts.push(`${channels(live.streams)} in use`);
    if (live.clock_skew_ms != null && Math.abs(live.clock_skew_ms) >= 500) facts.push(`Clock ${skewWord(live.clock_skew_ms)} off`);
  } else if (live.kind === 'downstream') {
    if (live.bytes > 0) facts.push(`${bytes(live.bytes)} sent`);
  } else if (live.kind === 'neighbor') {
    if (row.roles.length > 0) facts.push(row.roles.join(', '));
    if (row.zone) facts.push(`Zone ${row.zone}`);
  } else if (live.reachable === true && live.streams != null) {
    facts.push(`${channels(live.streams)}${live.off_air ? `, ${int(live.off_air)} off air` : ''}`);
  }
  // The summary columns of All servers: for a node with dashboard access, the other server's own numbers.
  if (summary?.reachable && live.kind !== 'managed' && summary.streams_total != null) {
    facts.push(`${channels(summary.streams_total)}${summary.streams_error ? `, ${int(summary.streams_error)} with errors` : ''}`);
  }
  // How long the other server has been running: its own status (neighbor, managed) or, for a node with dashboard access, its summary.
  const up = row.uptime_s ?? (summary?.reachable ? summary.uptime_s : null);
  if (up != null && up >= 0) facts.push(`Up ${duration(up)}`);
  if (row.version) facts.push(`gammity ${row.version}`);
  return facts;
}

/** The load bars of a neighbor (CPU, bandwidth, sessions), empty for the other relations and for this server without data. */
export function barsOf(row: NodeRow): LoadBar[] {
  if (row.live.kind !== 'neighbor' || !row.live.load) return [];
  return loadBars({ status: { load: row.live.load, capacity: row.live.capacity ?? undefined } });
}

/**
 * The line under the state of a neighbor in maintenance. The state already says how far the move is
 * ("Maintenance: moved 8 of 12"), so this adds only what it does not: streams still moving and
 * streams that cannot move. Null when there is nothing to add.
 */
export function maintenanceLine(row: NodeRow): string | null {
  if (row.live.kind !== 'neighbor' || !inMaintenance(row)) return null;
  const m = row.live.maintenance;
  const parts: string[] = [];
  if (m?.moving) parts.push(`${int(m.moving)} moving`);
  if (m?.blocked && m.blocked.length > 0) parts.push(`${int(m.blocked.length)} cannot move`);
  return parts.length > 0 ? parts.join(', ') : null;
}

// ---- the row ---------------------------------------------------------------------------------------

/** Everything a row of the list shows, derived from its entries. */
export interface RowModel {
  key: string;
  id: string;
  /** The name it is shown with: its name, else its id. */
  title: string;
  /** The id as well, when a name replaces it. */
  idLine: string | null;
  relations: Relation[];
  thisServer: boolean;
  /** One state per entry; a mutual link has two when they differ. */
  states: RowState[];
  /** The state shown first: the worst of the entries. */
  state: RowState;
  address: string | null;
  facts: string[];
  bars: LoadBar[];
  maintenance: string | null;
  /** The address of the dashboard of that server (null: none known). */
  dashboard: string | null;
  /** Whether the row is a neighbor that can be put in maintenance. */
  canMaintain: boolean;
  inMaintenance: boolean;
  /** The entries, for the menu (rotate, turn off, remove). */
  rows: NodeRow[];
}

const SEVERITY: Record<MarkState, number> = { error: 4, degraded: 3, starting: 2, idle: 1, no_input: 1, onair: 0, off: 0 };

/** The dashboard address of a row: the `manage.url` of any of its entries; null when none has dashboard access. */
export function dashboardOf(rows: NodeRow[]): string | null {
  const url = rows.find((r) => r.manage?.url)?.manage?.url;
  return url ? url.replace(/\/+$/, '') : null;
}

/** Builds the model of one row. `summaries` are the other servers' own numbers by name (`GET /servers/overview`). */
export function rowModel(group: NodeGroup, summaries: Map<string, ServerOverview> = new Map()): RowModel {
  const states = group.rows.map(rowState);
  const worst = states.reduce((a, b) => (SEVERITY[b.mark] > SEVERITY[a.mark] ? b : a), states[0]);
  const neighbor = group.rows.find((r) => r.relation === 'neighbor');
  const address = group.rows.find((r) => r.address)?.address ?? null;
  const facts: string[] = [];
  for (const r of group.rows) {
    for (const f of factsOf(r, summaries.get(r.id))) if (!facts.includes(f)) facts.push(f);
  }
  const name = group.rows.find((r) => r.name)?.name ?? null;
  return {
    key: group.key,
    id: group.id,
    title: name ?? group.id,
    idLine: name && name !== group.id ? group.id : null,
    relations: relationsOf(group),
    thisServer: group.rows.some((r) => r.this_server),
    states,
    state: worst,
    address,
    facts,
    bars: neighbor ? barsOf(neighbor) : [],
    maintenance: neighbor ? maintenanceLine(neighbor) : null,
    dashboard: dashboardOf(group.rows),
    canMaintain: !!neighbor && !neighbor.this_server && neighbor.state !== 'unavailable',
    inMaintenance: !!neighbor && inMaintenance(neighbor),
    rows: group.rows,
  };
}

/** The rows of the list as models, filtered and in display order. */
export function listModels(overview: NodesOverview | null, filter: Relation | null, summaries?: Map<string, ServerOverview>): RowModel[] {
  if (!overview) return [];
  return groupRows(overview.nodes)
    .filter((g) => inFilter(g, filter))
    .map((g) => rowModel(g, summaries));
}

/** The warnings above the list: a row in a state that needs attention, one sentence each. */
export function warningsOf(overview: NodesOverview | null): string[] {
  if (!overview) return [];
  const out: string[] = [];
  for (const row of overview.nodes) {
    const state = rowState(row);
    if (!state.bad && !(row.live.kind === 'upstream' && Math.abs(row.live.clock_skew_ms ?? 0) >= 5000)) continue;
    const who = row.name ?? row.id;
    if (state.bad) out.push(`${who}: ${state.word}${state.reason ? `. ${state.reason}` : '.'}`);
    if (row.live.kind === 'upstream' && Math.abs(row.live.clock_skew_ms ?? 0) >= 5000) out.push(`${who}: clock differs by ${skewWord(row.live.clock_skew_ms)}; signed requests may be refused.`);
  }
  return out;
}

// ---- the older spelling -------------------------------------------------------------------------------

/** How many servers are still written in the older spelling (mirror rules are rules, not servers). */
export function legacyServers(legacy: NodesLegacy | undefined): number {
  return legacy ? legacy.peers + legacy.upstreams + legacy.cluster_nodes + legacy.servers : 0;
}

/** The banner sentence, or null when nothing is written the older way. */
export function legacySentence(legacy: NodesLegacy | undefined): string | null {
  if (!legacy) return null;
  const servers = legacyServers(legacy);
  if (servers > 0) return `${servers} ${servers === 1 ? 'server is' : 'servers are'} written the older way.`;
  if (legacy.mirrors > 0) return `${legacy.mirrors} mirror ${legacy.mirrors === 1 ? 'rule is' : 'rules are'} written the older way.`;
  return null;
}

/** The text a review dialog shows for the config changes of a conversion: one block per path. */
export function changesText(changes: { path: string; before?: unknown; after?: unknown }[], side: 'before' | 'after'): string {
  return changes
    .map((c) => {
      const value = side === 'before' ? c.before : c.after;
      return value === undefined ? '' : `${c.path}: ${JSON.stringify(value, null, 2)}`;
    })
    .filter((s) => s !== '')
    .join('\n');
}

// ---- what a row action writes -----------------------------------------------------------------------------

type Obj = Record<string, unknown>;

/** Where the entry of a row sits in the config document, by the spelling the list reports. */
function listOf(config: Obj, spelling: string): { parent: Obj; key: string } | null {
  const at = (path: string[]): Obj | null => {
    let cur: unknown = config;
    for (const p of path) {
      if (!cur || typeof cur !== 'object') return null;
      cur = (cur as Obj)[p];
    }
    return cur && typeof cur === 'object' ? (cur as Obj) : null;
  };
  switch (spelling) {
    case 'nodes':
      return { parent: config, key: 'nodes' };
    case 'link.upstreams':
      return at(['link']) ? { parent: at(['link'])!, key: 'upstreams' } : null;
    case 'link.peers':
      return at(['link']) ? { parent: at(['link'])!, key: 'peers' } : null;
    case 'cluster.nodes':
      return at(['cluster']) ? { parent: at(['cluster'])!, key: 'nodes' } : null;
    case 'ui.servers':
      return at(['ui']) ? { parent: at(['ui'])!, key: 'servers' } : null;
    default:
      return null;
  }
}

/** The key of an entry in its list: a managed server of `ui.servers` is named by `name`, the rest by `id`. */
function matches(entry: Obj, row: NodeRow): boolean {
  if (row.spelling === 'ui.servers') return entry.name === row.id;
  if (row.spelling === 'nodes') return entry.id === row.id && entry.relation === row.relation;
  return entry.id === row.id;
}

/**
 * The config with the entry of `row` removed, or turned off / on (`enabled`). Null when the entry is
 * not there (the config moved on) or the relation has no off switch. The input is not changed.
 */
export function editEntry(config: Obj, row: NodeRow, change: { remove: true } | { enabled: boolean }): Obj | null {
  const next = JSON.parse(JSON.stringify(config)) as Obj;
  const where = listOf(next, row.spelling);
  const list = where ? (where.parent[where.key] as Obj[] | undefined) : undefined;
  if (!where || !Array.isArray(list)) return null;
  const at = list.findIndex((e) => matches(e, row));
  if (at < 0) return null;
  if ('remove' in change) {
    list.splice(at, 1);
    if (list.length === 0) delete where.parent[where.key];
  } else {
    if (row.relation !== 'upstream' && row.relation !== 'downstream') return null;
    if (change.enabled) delete list[at].enabled;
    else list[at].enabled = false;
  }
  // An emptied section of the older spelling goes with its last list.
  for (const section of ['link', 'ui'] as const) {
    const s = next[section];
    if (s && typeof s === 'object' && Object.keys(s as Obj).length === 0) delete next[section];
  }
  return next;
}

/** Whether the entry can be turned off and on (a link entry has `enabled`). */
export function canTurnOff(row: NodeRow): boolean {
  return row.relation === 'upstream' || row.relation === 'downstream';
}

/** Whether the entry is turned off now. */
export function isTurnedOff(row: NodeRow): boolean {
  return row.state === 'disabled';
}

/** The part of the config a change touches, for the review dialog: the list the entry sits in. */
export function sectionOf(config: Obj, spelling: string): unknown {
  const where = listOf(config, spelling);
  return where ? where.parent[where.key] : undefined;
}
