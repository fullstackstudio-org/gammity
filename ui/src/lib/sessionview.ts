// The Sessions overview as plain functions: how sessions are grouped (by client, by stream, or not
// at all), the client chips of the summary bar, the application a caller names, and the wording of
// the confirmation before sessions are closed. Type-only imports, so the unit tests load it as is.

import { clientLabel, type Labelled } from './clients.ts';

export interface SessionLike extends Labelled {
  id: number;
  stream: string;
  protocol: string;
  bitrate_bps: number;
  bytes_sent: number;
  client_app?: string | null;
}

export type GroupMode = 'client' | 'stream' | 'flat';
export type LabelKind = ReturnType<typeof clientLabel>['kind'];

export interface Group<T> {
  key: string;
  title: string;
  /** What the title is: a known client, a user, a claimed name, an address or a stream. */
  kind: LabelKind | 'stream';
  /** The application the callers of the group name, when they all agree on one. */
  app: string | null;
  /** Distinct client addresses, in order of first appearance. */
  addresses: string[];
  sessions: T[];
  rate: number;
  bytes: number;
  /** Distinct streams in the group. */
  streams: number;
}

/**
 * The application a caller names (the `a` field of an SRT stream id) as a person reads it. Flussonic
 * sends `v26.11-0-release`, which is shown as "Flussonic 26.11"; anything else is shown as sent.
 */
export function appLabel(app: string | null | undefined): string | null {
  if (!app) return null;
  const flussonic = /^v(\d+(?:\.\d+)+)-\d+-release$/.exec(app);
  return flussonic ? `Flussonic ${flussonic[1]}` : app;
}

const addressOf = (s: Labelled) => s.ip ?? s.remote ?? null;

/** What a session is grouped under when grouping by client: the name that its Client column shows. */
export function clientKey(s: Labelled): string {
  const l = clientLabel(s);
  return `${l.kind}:${l.text}`;
}

function summarise<T extends SessionLike>(key: string, title: string, kind: Group<T>['kind'], sessions: T[]): Group<T> {
  const apps = new Set(sessions.map((s) => s.client_app).filter((a): a is string => !!a));
  const addresses: string[] = [];
  for (const s of sessions) {
    const a = addressOf(s);
    if (a && !addresses.includes(a)) addresses.push(a);
  }
  return {
    key,
    title,
    kind,
    app: apps.size === 1 ? appLabel([...apps][0]) : null,
    addresses,
    sessions,
    rate: sessions.reduce((sum, s) => sum + s.bitrate_bps, 0),
    bytes: sessions.reduce((sum, s) => sum + s.bytes_sent, 0),
    streams: new Set(sessions.map((s) => s.stream)).size,
  };
}

// Named clients first, then users, claimed names, and bare addresses last.
const KIND_ORDER: Record<string, number> = { client: 0, user: 1, claimed: 2, ip: 3, none: 4, stream: 0 };

/** The sessions in display groups. `flat` is one group without a title. */
export function groupSessions<T extends SessionLike>(list: T[], mode: GroupMode, streamName: (id: string) => string): Group<T>[] {
  if (mode === 'flat') return list.length === 0 ? [] : [summarise('all', '', 'stream', list)];
  const buckets = new Map<string, { title: string; kind: Group<T>['kind']; list: T[] }>();
  for (const s of list) {
    const label = mode === 'client' ? clientLabel(s) : null;
    const key = mode === 'client' ? clientKey(s) : s.stream;
    const bucket = buckets.get(key) ?? {
      title: label ? label.text : streamName(s.stream),
      kind: (label ? label.kind : 'stream') as Group<T>['kind'],
      list: [],
    };
    bucket.list.push(s);
    buckets.set(key, bucket);
  }
  return [...buckets.entries()]
    .map(([key, b]) => summarise(key, b.title, b.kind, b.list))
    .sort((a, b) => (KIND_ORDER[a.kind] ?? 9) - (KIND_ORDER[b.kind] ?? 9) || a.title.localeCompare(b.title, undefined, { numeric: true }));
}

export interface ClientChip {
  /** The name to filter on: what the Client column shows. */
  name: string;
  kind: LabelKind;
  sessions: number;
  /** Different streams this client pulls. */
  streams: number;
  rate: number;
}

/** The named clients (known, user or claimed; not bare addresses) with their numbers, busiest first. */
export function clientChips(list: SessionLike[]): ClientChip[] {
  const by = new Map<string, SessionLike[]>();
  for (const s of list) {
    const l = clientLabel(s);
    if (l.kind === 'ip' || l.kind === 'none') continue;
    by.set(l.text, [...(by.get(l.text) ?? []), s]);
  }
  return [...by.entries()]
    .map(([name, sessions]) => ({
      name,
      kind: clientLabel(sessions[0]).kind,
      sessions: sessions.length,
      streams: new Set(sessions.map((s) => s.stream)).size,
      rate: sessions.reduce((sum, s) => sum + s.bitrate_bps, 0),
    }))
    .sort((a, b) => b.sessions - a.sessions || b.rate - a.rate || a.name.localeCompare(b.name));
}

/** Whether a session belongs to the client `name` as the chips and the filter know it. */
export function isNamed(s: Labelled, name: string): boolean {
  return clientLabel(s).text === name || s.client === name || s.client_claimed === name;
}

/** The question before closing sessions: a title and what happens. */
export function closeQuestion(list: (SessionLike & { stream: string })[], streamName: (id: string) => string): { title: string; text: string } {
  const text = 'The client is disconnected and may reconnect.';
  if (list.length !== 1) return { title: `Close ${list.length} sessions?`, text: `${text} Every selected session is closed.` };
  const s = list[0];
  const l = clientLabel(s);
  const ip = addressOf(s);
  const who = l.kind === 'ip' || l.kind === 'none' ? '' : ` of ${l.text}${l.kind === 'claimed' ? ' (claimed)' : ''}`;
  const at = ip ? ` (${ip})` : '';
  return { title: `Close the ${streamName(s.stream)} session${who}${at}?`, text };
}
