// Recording on one server of the cluster (Nodes plan, task 13): the `dvr` policy of a neighbor entry
// (`record`, `retention_h`, `storage_sync`, `fallback`) as a form, what each choice writes, what a
// change stops or starts, and what the cluster says about the node's recordings now. Pure functions of
// plain objects (no Svelte, no window), so the unit tests load this file on its own. Nothing here
// changes the objects it is given.

import type { ClusterDvr, NodeStatus } from './api-types';
import { selectorOf } from './link.ts';
import { emptySelection, matchCount, selectionWords, type Selection } from './nodepage.ts';

type Obj = Record<string, unknown>;

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);
const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

/** Which channels the server records: every channel with a recording, a selection of them, or none. */
export type RecordMode = 'all' | 'selection' | 'none';

/** What the server does with a catch-up request for a recording it does not hold; `inherit` follows the cluster. */
export type FallbackChoice = 'inherit' | 'proxy' | 'redirect' | 'off';

/** The recording policy as the page edits it. */
export interface RecordingForm {
  record: RecordMode;
  /** The channels of a selection (empty unless `record` is `selection`). */
  selection: Selection;
  /** The most days any recording is kept here; null: each channel keeps what it asks for. */
  days: number | null;
  /** The server exchanges recordings with other servers (default on). */
  storageSync: boolean;
  fallback: FallbackChoice;
}

/** A channel, as far as the policy cares: its id, category, tags and whether it has a recording. */
export interface RecordingChannel {
  id: string;
  category?: string | null;
  tags?: string[] | null;
  dvr?: { enabled?: boolean | null } | null;
}

/** Whether a channel records at all (it has a `dvr` section that is not switched off). */
export const hasRecording = (c: RecordingChannel): boolean => isObj(c.dvr) && c.dvr.enabled !== false;

// ---- reading and writing the policy -------------------------------------------------------------------------

/** The `dvr` policy a node entry has (a clone), `{}` without one. */
export function policyOf(entry: Obj): Obj {
  return isObj(entry.dvr) ? clone(entry.dvr) : {};
}

/** Hours of retention as days: 120 is 5, 36 is 1.5. */
export const daysOfHours = (hours: number): number => Math.round((hours / 24) * 100) / 100;

/** Days as hours of retention (at least 1; the config counts whole hours). */
export const hoursOfDays = (days: number): number => Math.max(1, Math.round(days * 24));

/** The form of the policy a node entry writes. Nothing written is the default: every channel, no ceiling, exchange on, follow the cluster. */
export function recordingOf(entry: Obj): RecordingForm {
  const p = policyOf(entry);
  const r = p.record;
  const empty: Selection = { ids: [], categories: [], tags: [] };
  const record: RecordMode = r === 'none' ? 'none' : isObj(r) ? 'selection' : 'all';
  const f = p.fallback;
  return {
    record,
    selection: isObj(r) ? { ids: strings(r.ids), categories: strings(r.categories), tags: strings(r.tags) } : empty,
    days: typeof p.retention_h === 'number' && p.retention_h > 0 ? daysOfHours(p.retention_h) : null,
    storageSync: p.storage_sync !== false,
    fallback: f === 'proxy' || f === 'redirect' || f === 'off' ? f : 'inherit',
  };
}

/** The entry with the policy written for `f`: only what differs from the defaults, and no `dvr` at all when nothing differs. */
export function withRecording(entry: Obj, f: RecordingForm): Obj {
  const out = clone(entry);
  const p: Obj = {};
  if (f.record === 'none') p.record = 'none';
  else if (f.record === 'selection') p.record = selectorOf(f.selection.ids, f.selection.categories, f.selection.tags) ?? {};
  if (f.days !== null && Number.isFinite(f.days) && f.days > 0) p.retention_h = hoursOfDays(f.days);
  if (!f.storageSync) p.storage_sync = false;
  if (f.fallback !== 'inherit') p.fallback = f.fallback;
  if (Object.keys(p).length > 0) out.dvr = p;
  else delete out.dvr;
  return out;
}

/** The entry with the form changed in the fields `patch` names. */
export const patchRecording = (entry: Obj, patch: Partial<RecordingForm>): Obj => withRecording(entry, { ...recordingOf(entry), ...patch });

/** Whether the entry writes any recording policy (what the node does differs from "records everything it is given"). */
export const hasPolicy = (entry: Obj): boolean => Object.keys(policyOf(entry)).length > 0;

/** The days a person typed, read as a number: empty is "no ceiling" (null); anything else that is not a positive number is NaN. */
export function parseDays(text: string): number | null {
  const t = text.trim().replace(',', '.');
  if (t === '') return null;
  const n = Number(t);
  return Number.isFinite(n) && n > 0 && hoursOfDays(n) <= 4_294_967_295 ? n : Number.NaN;
}

/** What blocks a save: a selection that names nothing, or a retention that is not a number of days. */
export function recordingProblem(entry: Obj): string | null {
  const p = policyOf(entry);
  const f = recordingOf(entry);
  if (f.record === 'selection' && emptySelection(f.selection)) return 'Name at least one channel, category or tag, or choose another option for what it records.';
  if (p.retention_h !== undefined && !(typeof p.retention_h === 'number' && Number.isInteger(p.retention_h) && p.retention_h >= 1)) return 'Enter a number of days above zero, or leave it empty.';
  return null;
}

// ---- words ---------------------------------------------------------------------------------------------------------

/** The choices of "What it records". */
export const RECORD_CHOICES: { key: RecordMode; label: string; hint: string }[] = [
  { key: 'all', label: 'All', hint: 'Every channel that has a recording is recorded on this server.' },
  { key: 'selection', label: 'A selection', hint: 'Only the channels with these ids, categories or tags. The other channels are not recorded here.' },
  { key: 'none', label: 'None', hint: 'Nothing is recorded on this server. Its catch-up comes from the servers that record.' },
];

/** What a fallback is, as the choice of "When a recording is not here". */
export const FALLBACK_WORDS: Record<Exclude<FallbackChoice, 'inherit'>, { label: string; hint: string; phrase: string }> = {
  proxy: { label: 'Fetch it through this server', hint: 'The viewer stays on this server. It fetches the recording from the server that has it, so that server needs no address for viewers.', phrase: 'fetch it through this server' },
  redirect: { label: 'Send the viewer there', hint: 'The viewer is sent to the server that has the recording. That server needs an address for viewers.', phrase: 'send the viewer to the server that has it' },
  off: { label: 'Nothing', hint: 'Only what this server recorded itself can be played back. The rest is not found.', phrase: 'do nothing: only its own recordings play' },
};

/** The cluster-wide setting as the config writes it (`cluster.dvr_fallback`); absent means `proxy`. */
export function clusterFallback(config: unknown): Exclude<FallbackChoice, 'inherit'> {
  const c = isObj(config) && isObj(config.cluster) ? config.cluster.dvr_fallback : undefined;
  return c === 'redirect' || c === 'off' ? c : 'proxy';
}

/** The choices of "When a recording is not here", the first one naming what the cluster does now. */
export function fallbackChoices(cluster: Exclude<FallbackChoice, 'inherit'>): { key: FallbackChoice; label: string; hint: string }[] {
  return [
    { key: 'inherit', label: 'Same as the cluster', hint: `Follows the cluster: ${FALLBACK_WORDS[cluster].phrase}.` },
    ...(['proxy', 'redirect', 'off'] as const).map((k) => ({ key: k, label: FALLBACK_WORDS[k].label, hint: FALLBACK_WORDS[k].hint })),
  ];
}

/** "5 days", "1.5 days", "1 hour", "12 hours": a retention in the words a person thinks in. */
export function retentionWords(hours: number): string {
  if (hours < 24) return `${hours} ${hours === 1 ? 'hour' : 'hours'}`;
  const d = daysOfHours(hours);
  return `${d} ${d === 1 ? 'day' : 'days'}`;
}

/** What a policy records among `channels`, in numbers: how many channels record, of how many that have a recording. */
export function recordedCount(f: Pick<RecordingForm, 'record' | 'selection'>, channels: RecordingChannel[]): { records: number; of: number } {
  const withDvr = channels.filter(hasRecording);
  if (f.record === 'none') return { records: 0, of: withDvr.length };
  if (f.record === 'all') return { records: withDvr.length, of: withDvr.length };
  return { records: matchCount(f.selection, withDvr), of: withDvr.length };
}

/** The channels (ids) a policy records among `channels`. */
function recordedIds(f: Pick<RecordingForm, 'record' | 'selection'>, channels: RecordingChannel[]): Set<string> {
  const withDvr = channels.filter(hasRecording);
  if (f.record === 'none') return new Set();
  if (f.record === 'all') return new Set(withDvr.map((c) => c.id));
  return new Set(withDvr.filter((c) => matchCount(f.selection, [c]) > 0).map((c) => c.id));
}

const channelsOf = (n: number) => `${n} ${n === 1 ? 'channel' : 'channels'}`;

/**
 * The sentences the review starts with for a change of the recording policy: which channels stop or start
 * recording on the node, what the new ceiling cuts, and what changes about exchanging recordings and about a
 * recording that is not here. Empty when nothing changes. `channels` is null while this server's channels are
 * not known: the sentences then say it without counting.
 */
export function recordingNotes(node: string, saved: Obj, draft: Obj, channels: RecordingChannel[] | null, cluster: Exclude<FallbackChoice, 'inherit'> = 'proxy'): string[] {
  const a = recordingOf(saved);
  const b = recordingOf(draft);
  const notes: string[] = [];
  const sel = (f: RecordingForm) => JSON.stringify([f.record, f.record === 'selection' ? f.selection : null]);
  if (sel(a) !== sel(b)) {
    if (channels) {
      const before = recordedIds(a, channels);
      const after = recordedIds(b, channels);
      const stop = [...before].filter((id) => !after.has(id));
      const start = [...after].filter((id) => !before.has(id));
      if (stop.length > 0) notes.push(`${channelsOf(stop.length)} ${stop.length === 1 ? 'stops' : 'stop'} recording on ${node}: ${listed(stop)}. Only the recording stops, the channel keeps running. Its catch-up there comes from the servers that record it.`);
      if (start.length > 0) notes.push(`${channelsOf(start.length)} ${start.length === 1 ? 'starts' : 'start'} recording on ${node}: ${listed(start)}.`);
      if (stop.length === 0 && start.length === 0) notes.push(`What ${node} records changes; the channels that record stay the same.`);
    } else if (b.record === 'none') notes.push(`${node} stops recording every channel. Only the recording stops, the channel keeps running.`);
    else if (b.record === 'selection') notes.push(`${node} records only ${selectionWords(b.selection)}; the other channels stop recording there.`);
    else notes.push(`${node} records every channel that has a recording.`);
  }
  if (a.days !== b.days) {
    if (b.days === null) notes.push(`${node} no longer cuts what a channel keeps; each channel keeps what it asks for.`);
    else notes.push(`${node} keeps recordings for at most ${retentionWords(hoursOfDays(b.days))}. Anything older is removed from it; a channel that asks for less keeps less.`);
  }
  if (a.storageSync !== b.storageSync) {
    notes.push(b.storageSync ? `${node} exchanges recordings with the other servers again.` : `${node} stops exchanging recordings with the other servers, in both directions: it copies nothing from them and they copy nothing from it.`);
  }
  if (a.fallback !== b.fallback) {
    const now = b.fallback === 'inherit' ? cluster : b.fallback;
    notes.push(`When a recording is not on ${node}, it will ${FALLBACK_WORDS[now].phrase}${b.fallback === 'inherit' ? ' (like the cluster)' : ''}.`);
  }
  return notes;
}

/** "a, b and c" for a few ids; the first five and a count after that. */
function listed(ids: string[]): string {
  const sorted = [...ids].sort();
  const shown = sorted.slice(0, 5);
  const rest = sorted.length - shown.length;
  const text = shown.length > 1 ? `${shown.slice(0, -1).join(', ')} and ${shown[shown.length - 1]}` : shown[0];
  return rest > 0 ? `${shown.join(', ')} and ${rest} more` : text;
}

// ---- what the cluster says about the node's recordings ----------------------------------------------------------

export interface RecordingEffect {
  /** Channels it holds recordings of: what it recorded and, until the retention ends, what it recorded before a policy stopped that. */
  holds: number;
  /** Of those, the channels it only copies from other nodes (`mirror`). */
  copies: number;
  /** The start of the oldest recording it holds (Unix milliseconds); null when it holds none. */
  oldestMs: number | null;
  /** Archive space used and available, in GB, when the node reports it. */
  usedGb: number | null;
  capacityGb: number | null;
}

/** What node `node` holds, from `GET /cluster/dvr` (what every node holds) and the status of the node. Null while the cluster has not answered. */
export function effectOf(node: string, dvr: ClusterDvr | null | undefined, status?: Pick<NodeStatus, 'usage' | 'capacity'> | null): RecordingEffect | null {
  if (!dvr || !dvr.enabled) return null;
  let holds = 0;
  let copies = 0;
  let oldest: number | null = null;
  for (const s of dvr.streams) {
    const n = s.nodes.find((x) => x.node === node);
    if (!n) continue;
    holds++;
    if (n.mode === 'mirror') copies++;
    for (const r of n.ranges) if (oldest === null || r.from_ms < oldest) oldest = r.from_ms;
  }
  const used = status?.usage?.dvr_gb;
  const cap = status?.capacity?.dvr_gb;
  return { holds, copies, oldestMs: oldest, usedGb: typeof used === 'number' ? used : null, capacityGb: typeof cap === 'number' ? cap : null };
}

/** The oldest recording as "3 d 4 h" before `now`, or "None yet". */
export function oldestWords(oldestMs: number | null, now: number, duration: (seconds: number) => string): string {
  return oldestMs === null ? 'None yet' : `${duration(Math.max(0, now - oldestMs) / 1000)} back`;
}

/** "12 of 200 GB" (or "12 GB" without a capacity); a number to one decimal at most. */
export function spaceWords(usedGb: number | null, capacityGb: number | null): string {
  const n = (v: number) => (Math.round(v * 10) / 10).toLocaleString('en-GB');
  if (usedGb === null) return capacityGb === null ? 'Not reported' : `${n(capacityGb)} GB available`;
  return capacityGb === null ? `${n(usedGb)} GB used` : `${n(usedGb)} of ${n(capacityGb)} GB used`;
}

// ---- the Add node wizard ----------------------------------------------------------------------------------------------

/** The `dvr` policy a new neighbor starts with, as the join code carries it: nothing for "All", the keyword or the selection otherwise. */
export function startingPolicy(record: RecordMode, selection: Selection): Obj | undefined {
  if (record === 'all') return undefined;
  if (record === 'none') return { record: 'none' };
  const picked = selectorOf(selection.ids, selection.categories, selection.tags);
  return picked ? { record: picked } : undefined;
}
