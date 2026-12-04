// Helpers of the EPG settings: the table of guide sources, the sentence that says where a guide
// comes from, and what each source is published as (its exports). Two plain concepts, used the
// same way everywhere on these pages:
//
//   Guide source  = where the programme guide comes from (`epg.sources[]`)
//   Published as  = what gammity makes of it: an XMLTV file or link (`epg.exports[]`)
//
// An export is never called a source. The config model stays `epg.exports[]`; only the dashboard
// shows an export under the source it reads.
//
// Only a type import: the unit tests load this file too.

import type { EpgSourceStatus } from './api-types';

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type Row = Record<string, any>;

export type SourceKind = 'eit' | 'xmltv' | 'hook';

export const sourceKind = (s: Row): SourceKind => (s.type === 'eit' ? 'eit' : s.type === 'hook' ? 'hook' : 'xmltv');

const str = (v: unknown): string => (typeof v === 'string' ? v : '');

/** The part of a URL a person recognises: host and path, no scheme, credentials or query. */
export function shortUrl(url: string): string {
  try {
    const u = new URL(url);
    const path = u.pathname === '/' ? '' : u.pathname;
    return `${u.host}${path}`;
  } catch {
    return url;
  }
}

/** The file name of a path ("/var/www/epg/tvoranje.xml" -> "tvoranje.xml"). */
export const fileName = (path: string): string => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** "service 26090", "3 services", "all services" for the `services` of an `eit` source. */
export function servicesText(services: unknown): string {
  if (Array.isArray(services)) {
    if (services.length === 0) return 'all services';
    return services.length === 1 ? `service ${services[0]}` : `${services.length} services`;
  }
  return 'all services';
}

/**
 * Where the guide of a source comes from, as a sentence a person can read:
 * "From the broadcast (EIT) of stream TV Oranje, service 26090",
 * "From an XMLTV URL epg.example.net/nl.xml", "From an XMLTV file /srv/guide.xml".
 * `streamName` turns a stream id into its name.
 */
export function guideSentence(s: Row, streamName: (id: string) => string | undefined = () => undefined): string {
  if (sourceKind(s) === 'eit') {
    const services = servicesText(s.services);
    if (str(s.adapter)) return `From the broadcast (EIT) of DVB adapter ${s.adapter}, ${services}`;
    if (str(s.stream)) return `From the broadcast (EIT) of stream ${streamName(s.stream) || s.stream}, ${services}`;
    return 'From the broadcast (EIT), no stream chosen yet';
  }
  if (sourceKind(s) === 'hook') return str(s.hook) ? `From hook ${s.hook}` : 'From a hook, none chosen yet';
  if (str(s.url)) return `From an XMLTV URL ${shortUrl(s.url)}`;
  if (str(s.path)) return `From an XMLTV file ${s.path}`;
  return 'From an XMLTV file or URL, no location set yet';
}

/** The stream an `eit` source reads, when it names one. */
export const sourceStream = (s: Row): string | null => (sourceKind(s) === 'eit' && str(s.stream) ? s.stream : null);

/** Whether an export reads source `id` (an export without a list of sources reads all of them). */
export function exportUses(e: Row, id: string): boolean {
  const list = e.sources;
  return !Array.isArray(list) || list.length === 0 || list.includes(id);
}

/** An export that names no sources reads every source. */
export const exportReadsAll = (e: Row): boolean => !Array.isArray(e.sources) || e.sources.length === 0;

/** The other sources an export reads besides `id`; empty when it reads only that one or all of them. */
export function otherSources(e: Row, id: string): string[] {
  return Array.isArray(e.sources) ? (e.sources as string[]).filter((x) => x !== id) : [];
}

/**
 * The exports that publish source `id`. Exports that read every source are left out unless
 * `withAll`: on the overview they are one line of their own, on the source page they are listed.
 */
export function exportsOf(exports: Row[], id: string, withAll = false): Row[] {
  return exports.filter((e) => (exportReadsAll(e) ? withAll : exportUses(e, id)));
}

/** What an export writes or serves, as short pieces: "tvoranje.xml", "/epg/tvoranje.xml". */
export function publishPlaces(e: Row): string[] {
  const out: string[] = [];
  if (str(e.file)) out.push(fileName(e.file));
  if (e.http === true) out.push(`/epg/${str(e.id)}.xml`);
  return out;
}

/** The channel id an export gives the channels of its source: the template, or "kept as in the source". */
export function channelIdOf(e: Row): string | null {
  return str(e.channel_id) || null;
}

/** "tvoranje.xml · channel id a07j" or "/epg/tv.xml" or "Not published" (an export with no place). */
export function publishedAs(e: Row): string {
  const places = publishPlaces(e);
  if (places.length === 0) return 'Only through the API';
  const id = channelIdOf(e);
  return `${places.join(' and ')}${id ? ` · channel id ${id}` : ''}`;
}

export type StatusKind = 'ok' | 'pending' | 'error' | 'unknown';

/** The state of a guide source for the table: `unknown` for a source the server does not run (yet). */
export const statusKind = (s: EpgSourceStatus | undefined): StatusKind => (s ? s.state : 'unknown');

/** One row of the table of guide sources. */
export interface SourceRow {
  index: number;
  id: string;
  cfg: Row;
  kind: SourceKind;
  status: EpgSourceStatus | undefined;
  exports: Row[];
  /** What the stream of an `eit` source is called. */
  stream: string | null;
  streamName: string | null;
  /** The first column: the stream name for an EIT source, otherwise the id. */
  title: string;
  sentence: string;
}

export function sourceRows(
  sources: Row[],
  exports: Row[],
  statuses: EpgSourceStatus[],
  streamName: (id: string) => string | undefined = () => undefined,
): SourceRow[] {
  const byId = new Map(statuses.map((s) => [s.id, s]));
  return sources.map((cfg, index) => {
    const id = str(cfg.id);
    const stream = sourceStream(cfg);
    const name = stream ? streamName(stream) || null : null;
    return {
      index,
      id,
      cfg,
      kind: sourceKind(cfg),
      status: byId.get(id),
      exports: exportsOf(exports, id),
      stream,
      streamName: name,
      title: stream ? name || stream : id,
      sentence: guideSentence(cfg, streamName),
    };
  });
}

export type SortKey = 'title' | 'type' | 'status' | 'published';

const STATUS_RANK: Record<StatusKind, number> = { error: 0, unknown: 1, pending: 2, ok: 3 };

/** Rows that match every word of `query` in their id, name, sentence or what they are published as. */
export function filterRows(rows: SourceRow[], query: string, kind: SourceKind | '', problems: boolean): SourceRow[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return rows.filter((r) => {
    if (kind && r.kind !== kind) return false;
    if (problems && statusKind(r.status) !== 'error') return false;
    if (words.length === 0) return true;
    const hay = [r.id, r.title, r.sentence, ...r.exports.map((e) => `${str(e.id)} ${publishedAs(e)} ${str(e.file)}`)].join(' ').toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}

export function sortRows(rows: SourceRow[], key: SortKey, dir: 1 | -1): SourceRow[] {
  const text = (a: string, b: string) => a.localeCompare(b, 'en', { numeric: true, sensitivity: 'base' });
  const out = rows.slice();
  out.sort((a, b) => {
    let d = 0;
    if (key === 'title') d = text(a.title, b.title);
    else if (key === 'type') d = text(a.kind, b.kind) || text(a.title, b.title);
    else if (key === 'status') d = STATUS_RANK[statusKind(a.status)] - STATUS_RANK[statusKind(b.status)] || text(a.title, b.title);
    else d = text(a.exports[0] ? publishedAs(a.exports[0]) : '~', b.exports[0] ? publishedAs(b.exports[0]) : '~') || text(a.title, b.title);
    return d * dir;
  });
  return out;
}

/** "48 guide sources · 48 published · 0 errors". */
export function summaryLine(rows: SourceRow[], allExports: Row[]): string {
  const n = rows.length;
  const published = rows.filter((r) => r.exports.length > 0 || allExports.some(exportReadsAll)).length;
  const errors = rows.filter((r) => statusKind(r.status) === 'error').length;
  return `${n} guide ${n === 1 ? 'source' : 'sources'} · ${published} published · ${errors} ${errors === 1 ? 'error' : 'errors'}`;
}

/** The status of a source as a short phrase, with `when` already turned into words ("2 min ago"). */
export function statusText(s: EpgSourceStatus | undefined, when: (t: string | null | undefined) => string): { main: string; detail: string | null } {
  if (!s) return { main: 'Not running yet', detail: 'The server does not run this source until the change is saved.' };
  if (s.state === 'error') {
    const known = s.events > 0 ? ' The last good guide is still used.' : '';
    return { main: `Failed ${when(s.last_error_at)}`, detail: `${s.last_error ?? 'The last refresh failed.'}${known}` };
  }
  if (s.state === 'pending') return { main: 'Waiting for the first data', detail: null };
  return { main: `Updated ${when(s.last_success)}`, detail: `${s.events.toLocaleString('en-GB')} programmes` };
}

// ---- new entries ---------------------------------------------------------------------------

/** The id of a new source, unique among `taken`. */
export function newSourceId(taken: Iterable<string>): string {
  const used = new Set(taken);
  for (let n = 1; ; n += 1) {
    const id = `guide-${n}`;
    if (!used.has(id)) return id;
  }
}

/** A new export of source `sourceId`: served at `/epg/<id>.xml` until a file is chosen. */
export function newExport(sourceId: string, taken: Iterable<string>): Row {
  const used = new Set(taken);
  let id = sourceId;
  for (let n = 2; used.has(id); n += 1) id = `${sourceId}-${n}`;
  return { id, sources: [sourceId], http: true };
}

/** Puts `next` where `prev` was in the `sources` of an export (a renamed source). */
export function renameInExport(e: Row, prev: string, next: string): void {
  if (!Array.isArray(e.sources)) return;
  const at = e.sources.indexOf(prev);
  if (at >= 0 && prev !== next) e.sources[at] = next;
}

/** What `sources` of an export becomes when source `id` stops existing: null when the export goes with it. */
export function withoutSource(e: Row, id: string): string[] | null {
  if (!Array.isArray(e.sources) || e.sources.length === 0) return [];
  const rest = (e.sources as string[]).filter((x) => x !== id);
  return rest.length === 0 ? null : rest;
}

/** Example of a channel id template, for the help text. */
export const CHANNEL_ID_PLACEHOLDERS: { name: string; means: string }[] = [
  { name: '{service_id}', means: 'the service id of the channel in the broadcast' },
  { name: '{tsid}', means: 'its transport stream id' },
  { name: '{onid}', means: 'its original network id' },
  { name: '{service_name}', means: 'the channel name in lower case, other characters as single dashes' },
  { name: '{stream_id}', means: 'the id of the stream whose EPG setting points at the channel' },
];
