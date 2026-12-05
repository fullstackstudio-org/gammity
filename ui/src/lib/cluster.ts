// Helpers of the cluster pages (task 15.14): the load bars of a node, GPU and sync summaries, the
// words for jobs and moves, the capacity hint of a group in the placement form and the standby
// switch rules. Pure functions of the API answers; the unit tests load this file on its own.

import { secs, tightenEffect } from './align.ts';
import type {
  AlignMemberView,
  AlignSetView,
  ClusterJobView,
  ClusterNodeView,
  GpuReport,
  NodeMaintenance,
  NodeState,
  SharedSync,
  StandbyView,
} from './api-types';

/** `ok` below 70 %, `warn` up to the balancer's default 85 %, `bad` above. */
export type Tone = 'ok' | 'warn' | 'bad';

export function toneOf(fraction: number): Tone {
  return fraction >= 0.85 ? 'bad' : fraction >= 0.7 ? 'warn' : 'ok';
}

/** One load bar: the fraction (null when the capacity is unknown) and the number printed next to it. */
export interface LoadBar {
  key: 'cpu' | 'bandwidth' | 'sessions';
  label: string;
  fraction: number | null;
  text: string;
  tone: Tone;
  /** Where the capacity comes from, when it was detected rather than set. */
  note?: string;
}

const mbps = (v: number) => (v >= 1000 ? `${(v / 1000).toFixed(v >= 10_000 ? 0 : 1)} Gbit/s` : `${Math.round(v)} Mbit/s`);

/** A number without a needless decimal: 10, 2.5. */
const short = (v: number) => (Number.isInteger(Math.round(v * 10) / 10) ? String(Math.round(v)) : (Math.round(v * 10) / 10).toFixed(1));

/** Bandwidth used against a capacity in one unit, the capacity's: `3.2 / 10 Gbit/s`, `120 / 500 Mbit/s`. */
export function bandwidthPair(used: number, cap: number): string {
  return cap >= 1000 ? `${short(used / 1000)} / ${short(cap / 1000)} Gbit/s` : `${Math.round(used)} / ${Math.round(cap)} Mbit/s`;
}

/** A link speed in words: `10 Gbit/s`, `100 Mbit/s`. */
export function linkSpeed(v: number): string {
  return v >= 1000 ? `${short(v / 1000)} Gbit/s` : `${Math.round(v)} Mbit/s`;
}

/** The bars of a node: CPU, outgoing bandwidth and viewer sessions. Without a status: none. */
export function loadBars(node: Pick<ClusterNodeView, 'status'>): LoadBar[] {
  const st = node.status;
  if (!st) return [];
  const load = st.load ?? {};
  const cap = st.capacity ?? {};
  const bars: LoadBar[] = [];
  const cpu = load.cpu_percent;
  bars.push(
    cpu == null
      ? { key: 'cpu', label: 'CPU', fraction: null, text: 'n/a', tone: 'ok' }
      : { key: 'cpu', label: 'CPU', fraction: Math.min(1, cpu / 100), text: `${Math.round(cpu)} %`, tone: toneOf(cpu / 100) },
  );
  const out = load.mbps_out ?? 0;
  const outCap = cap.mbps_out;
  const detected = st.detected?.mbps;
  const note = detected != null && outCap === detected ? `Detected link speed of ${(st.detected?.interfaces ?? []).join(', ') || 'the interface'}` : undefined;
  bars.push(
    outCap != null && outCap > 0
      ? { key: 'bandwidth', label: 'Out', fraction: Math.min(1, out / outCap), text: bandwidthPair(out, outCap), tone: toneOf(out / outCap), note }
      : { key: 'bandwidth', label: 'Out', fraction: null, text: mbps(out), tone: 'ok' },
  );
  const sessions = load.sessions ?? 0;
  const sCap = cap.sessions;
  bars.push(
    sCap != null && sCap > 0
      ? { key: 'sessions', label: 'Sessions', fraction: Math.min(1, sessions / sCap), text: `${sessions} of ${sCap}`, tone: toneOf(sessions / sCap) }
      : { key: 'sessions', label: 'Sessions', fraction: null, text: String(sessions), tone: 'ok' },
  );
  return bars;
}

/** One GPU of a node for the table: the sessions and memory it has in use and whether it is avoided. */
export interface GpuLine {
  id: string;
  name: string;
  sessions: string;
  memory: string | null;
  degraded: boolean;
}

export function gpuLines(gpus: GpuReport[] | undefined): GpuLine[] {
  return (gpus ?? []).map((g, i) => ({
    id: g.id ?? `gpu${g.index ?? i}`,
    name: g.name ?? g.id ?? `GPU ${g.index ?? i}`,
    sessions: g.max_sessions != null ? `${g.sessions ?? 0} of ${g.max_sessions}` : String(g.sessions ?? 0),
    memory:
      g.memory_max_mb != null ? `${Math.round((g.memory_used_mb ?? 0) / 1024 * 10) / 10} of ${Math.round(g.memory_max_mb / 1024 * 10) / 10} GiB` : g.memory_used_mb ? `${Math.round(g.memory_used_mb / 102.4) / 10} GiB` : null,
    degraded: g.degraded === true,
  }));
}

/** The words for the state of the node (the lamp's colour is not the only information). */
export const NODE_STATE_TEXT: Record<NodeState, string> = {
  up: 'Up',
  suspect: 'Suspect',
  down: 'Down',
  draining: 'Draining',
  incompatible: 'Incompatible',
  unauthorized: 'Key refused',
};

/** The lamp state (see Lamp.svelte) of a node. */
export function nodeLamp(state: NodeState): 'onair' | 'degraded' | 'starting' | 'error' | 'off' {
  switch (state) {
    case 'up':
      return 'onair';
    case 'suspect':
    case 'draining':
      return 'degraded';
    case 'down':
    case 'incompatible':
    case 'unauthorized':
      return 'error';
    default:
      return 'off';
  }
}

/** The clock skew in words; a warning above 5 s is the server's `clock_warning`. */
export function skewWord(ms: number | null | undefined): string {
  if (ms == null) return '-';
  const abs = Math.abs(ms);
  if (abs < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}

/** The config sync state of a node as a word and whether it needs attention. */
export function syncWord(shared: SharedSync | undefined | null): { text: string; bad: boolean } {
  if (!shared || !shared.enabled) return { text: 'Not shared', bad: false };
  if (shared.out_of_sync) return { text: 'Out of sync', bad: true };
  const a = shared.applied;
  if (!a) return { text: 'Waiting', bad: false };
  const c = shared.committed;
  if (c && (c.term !== a.term || c.seq !== a.seq)) return { text: 'Catching up', bad: false };
  return { text: 'In sync', bad: false };
}

/** Where the dashboard of another node is, for a click-through (null: no address known). */
export function nodeUiBase(
  nodeId: string,
  selfId: string | null | undefined,
  configNodes: { id: string; api_url?: string | null }[] | undefined,
): string | null {
  if (nodeId === selfId) return '';
  const url = configNodes?.find((n) => n.id === nodeId)?.api_url;
  return url ? url.replace(/\/+$/, '') : null;
}

/** The address of a stream on a node: this dashboard's route, or the other node's dashboard. */
export function streamHrefOn(base: string | null, stream: string): string | null {
  if (base === null) return null;
  return `${base}${base === '' ? '' : '/'}#/streams/${encodeURIComponent(stream)}`;
}

// ---- jobs ------------------------------------------------------------------------------------

export const JOB_KIND_TEXT: Record<string, string> = { ingest: 'Ingest', transcode: 'Transcode', dvr: 'Record' };

/** Why a job waits, as a short phrase. */
export function pendingText(job: ClusterJobView): string {
  const p = job.pending;
  if (!p) return '';
  return p.message || p.code;
}

/** The state of a job as one word. */
export function jobStateText(job: ClusterJobView): string {
  if (job.state === 'pending') return 'Pending';
  if (job.state === 'moving') return `Moving from ${job.handover_from ?? '?'}`;
  if (job.reported === 'fenced') return 'Fenced';
  if (job.reported === 'starting') return 'Starting';
  if (job.reported === 'running') return 'Running';
  return 'Assigned';
}

export const MOVE_CAUSE_TEXT: Record<string, string> = {
  placed: 'Placed',
  failover: 'Failover',
  invalid: 'Re-placed (invalid)',
  drain: 'Drain',
  rebalance: 'Rebalance',
  manual: 'Moved by hand',
  gpu_degraded: 'GPU degraded',
  gpu_upgrade: 'Moved to GPU',
};

/** Where a transcode ladder that wants a GPU encodes, in words (empty: not a GPU ladder, or not
 *  reported). A ladder the scheduler moved off the CPU says so. */
export function encodingText(job: ClusterJobView): string {
  switch (job.encoding) {
    case 'gpu':
      return job.cause === 'gpu_upgrade' ? `Moved to GPU on ${job.node ?? '?'}` : 'On a GPU';
    case 'partial':
      return 'Partly on the CPU: no GPU had room for all of it';
    case 'cpu':
      return 'On the CPU: no GPU had room';
    default:
      return job.state === 'moving' && job.cause === 'gpu_upgrade' ? `Moving to GPU on ${job.node ?? '?'}` : '';
  }
}

// ---- groups and the placement form -----------------------------------------------------------

/** What the placement form shows next to a group: how many nodes serve, and how much room they have. */
export interface GroupHint {
  nodes: number;
  up: number;
  /** Free CPU cores, bandwidth and sessions across the up nodes, where capacities are known. */
  text: string;
}

export function groupHint(
  group: { id: string; nodes: string[] } | undefined,
  nodes: Pick<ClusterNodeView, 'id' | 'state' | 'status'>[],
): GroupHint {
  if (!group) return { nodes: 0, up: 0, text: 'unknown group' };
  const members = nodes.filter((n) => group.nodes.includes(n.id));
  const up = members.filter((n) => n.state === 'up');
  let cores = 0;
  let haveCores = false;
  let outFree = 0;
  let haveOut = false;
  let gpus = 0;
  for (const n of up) {
    const cap = n.status?.capacity;
    const use = n.status?.usage;
    if (cap?.cpu != null) {
      haveCores = true;
      cores += Math.max(0, cap.cpu - (use?.cpu ?? 0));
    }
    if (cap?.mbps_out != null) {
      haveOut = true;
      outFree += Math.max(0, cap.mbps_out - (use?.mbps_out ?? 0));
    }
    gpus += (cap?.gpus ?? []).filter((g) => g.degraded !== true && g.enabled !== false).length;
  }
  const parts = [`${up.length} of ${members.length} node${members.length === 1 ? '' : 's'} up`];
  if (haveCores) parts.push(`${Math.round(cores * 10) / 10} cores free`);
  if (haveOut) parts.push(`${mbps(outFree)} out free`);
  if (gpus > 0) parts.push(`${gpus} GPU${gpus === 1 ? '' : 's'}`);
  return { nodes: members.length, up: up.length, text: parts.join(', ') };
}

/** The groups of the config that share `role`. */
export function groupsWithRole(groups: { id: string; nodes: string[]; roles?: string[] }[], role: string) {
  return groups.filter((g) => (g.roles ?? []).includes(role));
}

// ---- standby ---------------------------------------------------------------------------------

/** What the switch button does, and whether `force` may be offered (only when the peer is down). */
export interface SwitchPlan {
  /** The node that is active after the switch. */
  to: string;
  /** The peer answers: the switch is a hand-over. */
  graceful: boolean;
  /** `force` is on offer (the peer does not answer). */
  forceOffered: boolean;
  /** Why the plain switch is refused, if it is. */
  refused: string | null;
}

export function switchPlan(sb: StandbyView): SwitchPlan {
  if (sb.role === 'active') {
    // Handing over: the peer takes the active role.
    return {
      to: sb.peer.id,
      graceful: sb.peer.up,
      forceOffered: false,
      refused: sb.peer.up ? null : 'The other node does not answer, so it cannot take over. Nothing to hand over to.',
    };
  }
  // This node is passive or deciding: it takes the role.
  if (sb.peer.up) return { to: sb.node, graceful: true, forceOffered: false, refused: null };
  return { to: sb.node, graceful: false, forceOffered: true, refused: 'The other node does not answer. Promote this node by force only when you know the other node is not on air.' };
}

/** The witnesses in words: "2 of 3 reachable". */
export function witnessText(sb: StandbyView): string {
  if (sb.witnesses.length === 0) return 'none configured';
  const reachable = sb.witnesses.filter((w) => w.reachable === true).length;
  return `${reachable} of ${sb.witnesses.length} reachable`;
}

// ---- DVR -------------------------------------------------------------------------------------

/** Replication lag in words. */
export function lagWord(s: number | null | undefined): string {
  if (s == null) return '-';
  if (s < 1) return 'in step';
  if (s < 90) return `${Math.round(s)} s`;
  if (s < 5400) return `${Math.round(s / 60)} min`;
  return `${(s / 3600).toFixed(1)} h`;
}

export function lagTone(s: number | null | undefined): Tone {
  if (s == null) return 'ok';
  return s > 300 ? 'bad' : s > 30 ? 'warn' : 'ok';
}

/** Why a stream stays on a node in maintenance, in words. */
export const BLOCKED_REASON: Record<string, string> = {
  no_other_input: 'no other input',
  no_healthy_input: 'no other input is healthy',
  manual: 'input selected by hand',
};

const streamsWord = (n: number) => `${n} ${n === 1 ? 'stream' : 'streams'}`;

/**
 * The sentence of the Maintenance confirmation: how many streams on other nodes take their input
 * from this node, how many will switch to their next input and how many cannot (they stay on it).
 */
export function maintenanceConfirm(m: NodeMaintenance | undefined): string {
  const total = m?.streams ?? 0;
  const movable = Math.min(m?.movable ?? 0, total);
  const jobs = 'Its jobs move to other nodes one by one.';
  if (total === 0) return `${jobs} No stream on another node takes its input from it.`;
  const cannot = total - movable;
  const switching = movable === 0 ? 'none can switch' : `${movable} switch to their next input without a gap`;
  const staying = cannot === 0 ? '' : `, ${cannot} cannot (no other input) and stay on it`;
  return `${jobs} ${streamsWord(total)} on other nodes take their input from it: ${switching}${staying}.`;
}

/** The progress of a node in maintenance: `Moved 4 of 12 streams, 2 moving`. */
export function maintenanceProgress(m: NodeMaintenance | undefined): string {
  const total = m?.streams ?? 0;
  if (total === 0) return 'No stream takes its input from it.';
  const moving = m?.moving ? `, ${m.moving} moving` : '';
  return `Moved ${m?.moved ?? 0} of ${streamsWord(total)}${moving}`;
}

/**
 * The placeholder of `nodes[i].capacity.mbps_out` / `mbps_in` in the cluster settings: the link
 * speed the node detected (`Detected: 10 Gbit/s`), so an empty field shows what counts.
 */
export function capacityPlaceholder(
  path: string,
  configNodes: { id?: string }[] | undefined,
  nodes: Pick<ClusterNodeView, 'id' | 'status'>[] | undefined,
): string | undefined {
  const m = /nodes\[(\d+)\]\.capacity\.(mbps_out|mbps_in)$/.exec(path);
  if (!m) return undefined;
  const id = configNodes?.[Number(m[1])]?.id;
  const node = nodes?.find((n) => n.id === id);
  if (!node?.status) return undefined;
  const d = node.status.detected?.mbps;
  return d != null && d > 0 ? `Detected: ${linkSpeed(d)}` : 'Not detected: no limit';
}

// ---- Alignment view (Nodes, Alignment) ------------------------------------------------------------

/** A clock bound above this many milliseconds is marked: the plan's timing is then only as good as that. */
export const CLOCK_HIGH_MS = 100;

/** One channel of the alignment table. */
export interface AlignRow {
  key: string;
  members: AlignMemberView[];
  /** Members that are present and aligned. */
  aligned: number;
  /** Every member of the set, absent ones too. */
  total: number;
  absent: number;
  targetMs: number | null;
  spreadMs: number | null;
  worstMs: number | null;
  /** Some member is not aligned (an absent one counts). */
  notAligned: boolean;
}

/** The channels of the sets, the ones that are not aligned first, then by name. */
export function alignRows(sets: AlignSetView[]): AlignRow[] {
  const rows = sets.map((s): AlignRow => {
    const absent = s.members.filter((m) => !m.present).length;
    const aligned = s.members.filter((m) => m.present && m.state === 'aligned').length;
    return {
      key: s.key,
      members: s.members,
      aligned,
      total: s.members.length,
      absent,
      targetMs: s.target_ms ?? null,
      spreadMs: s.spread_ms ?? null,
      worstMs: s.worst_error_ms ?? null,
      notAligned: aligned < s.members.length,
    };
  });
  return rows.sort((a, b) => Number(b.notAligned) - Number(a.notAligned) || a.key.localeCompare(b.key, 'en', { numeric: true }));
}

/** `3 of 3`, and how many of the others are not here. */
export function alignedText(r: Pick<AlignRow, 'aligned' | 'total'>): string {
  return `${r.aligned} of ${r.total}`;
}

/** Whole milliseconds for the spread and the error: `45 ms`. */
export const msText = (ms: number | null | undefined): string => (ms == null ? '-' : `${Math.round(Math.abs(ms))} ms`);

/** The bound of the clock of one server against the decider's. */
export interface ClockBound {
  node: string;
  /** The largest bound over the channels it is a member of; null: none reported (the decider itself). */
  boundMs: number | null;
  high: boolean;
}

/** The clock bound per server over every set, the highest first. */
export function clockBounds(sets: AlignSetView[]): ClockBound[] {
  const map = new Map<string, number | null>();
  for (const s of sets) {
    for (const m of s.members) {
      const prev = map.get(m.node);
      const v = m.present && m.clock_uncertain_ms != null ? m.clock_uncertain_ms : null;
      map.set(m.node, v == null ? (prev ?? null) : Math.max(prev ?? 0, v));
    }
  }
  return [...map.entries()]
    .map(([node, boundMs]) => ({ node, boundMs, high: boundMs != null && boundMs > CLOCK_HIGH_MS }))
    .sort((a, b) => (b.boundMs ?? -1) - (a.boundMs ?? -1) || a.node.localeCompare(b.node, 'en', { numeric: true }));
}

/**
 * Servers of the cluster that do not support alignment: a node whose status says so (an older
 * version sends no `align` flag) or a set member reported `unsupported`. A capable node that
 * merely runs no aligned channel is not listed, and neither is a node whose status is not known
 * yet (never reached): its support is unknown, not absent. Nothing is listed while no set exists.
 */
export function unsupportedServers(sets: AlignSetView[], clusterNodes: { id: string; status?: { align?: boolean } | null }[]): string[] {
  if (sets.length === 0) return [];
  const flagged = new Set<string>();
  for (const s of sets) {
    for (const m of s.members) if (m.state === 'unsupported') flagged.add(m.node);
  }
  for (const n of clusterNodes) if (n.status && !n.status.align) flagged.add(n.id);
  return [...flagged].sort((a, b) => a.localeCompare(b, 'en', { numeric: true }));
}

/** The confirmation of "Tighten" for a selection: what it does and which channels skip picture. */
export function tightenSelection(rows: AlignRow[]): { title: string; detail: string } {
  const n = rows.length;
  const title = n === 1 ? 'Tighten this channel?' : `Tighten ${n} channels?`;
  const skips = rows
    .map((r) => ({ key: r.key, skipMs: tightenEffect(r.targetMs, r.members).skipMs }))
    .filter((r) => r.skipMs >= 250)
    .sort((a, b) => b.skipMs - a.skipMs);
  const lead = `Each moves to the smallest delay that fits the servers that are here. Servers that are absent are not counted.`;
  if (skips.length === 0) return { title, detail: `${lead} Nothing is skipped.` };
  const shown = skips.slice(0, 4).map((r) => `${r.key} (${secs(r.skipMs)})`);
  const more = skips.length > shown.length ? ` and ${skips.length - shown.length} more` : '';
  return {
    title,
    detail: `${lead} ${skips.length === 1 ? 'One channel skips' : `${skips.length} channels skip`} picture at one moment on every server, so viewers see one jump forward: ${shown.join(', ')}${more}.`,
  };
}
