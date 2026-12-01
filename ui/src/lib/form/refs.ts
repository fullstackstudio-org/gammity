// Settings whose value must come from a known list (an EPG source, an adapter, a stream, ...):
// which list a setting uses and what that list holds, read from the config the dashboard shows.
// The settings forms draw such a setting as a searchable select (SearchableSelect.svelte).

import type { Choice } from './SearchableSelect.svelte';

export interface RefSpec {
  /** Name of the list (`ctx.options[name]` can fill it, for example with the channels of a source). */
  list: string;
  /** What the setting takes, for the placeholder and the accessible name. */
  noun: string;
  /** A list of values (chips) instead of one value. */
  multiple?: boolean;
  /** Typed text that is not an option is accepted (the options are suggestions). */
  free?: boolean;
  /** "Add ..." is offered for text that is not an option (multiple only). */
  creatable?: boolean;
  /** The setting may be empty: offers "None". */
  clearable?: boolean;
  /** Whole numbers are stored as numbers. */
  numeric?: boolean;
}

/** `streams[3].epg.source` -> `streams.epg.source`. */
const plain = (path: string) => path.replace(/\[\d+\]/g, '');

/** The list a setting at `path` takes its value from, or null when it is free text. */
export function refSpec(path: string, list: boolean, kind: string = 'string'): RefSpec | null {
  const p = plain(path);
  const last = p.split('.').pop() ?? '';
  if (list) {
    // The upstreams of a gammity input or of a mirror rule.
    if (last === 'from' && (p.includes('inputs') || p.endsWith('mirrors.from'))) return { list: 'link-upstreams', noun: 'upstream', multiple: true };
    if (last === 'cams') return { list: 'softcam-ids', noun: 'softcam', multiple: true };
    if (last === 'streams') return { list: 'stream-ids', noun: 'stream', multiple: true };
    // The streams of a ladder: the renditions of one transcoder.
    if (last === 'variants') return { list: 'stream-ids', noun: 'stream', multiple: true };
    if (last === 'sources' && p.includes('exports')) return { list: 'epg-sources', noun: 'EPG source', multiple: true };
    if (last === 'tags') return { list: 'tag-ids', noun: 'tag', multiple: true, creatable: true };
    return null;
  }
  // Whole numbers are not ids (the `adapter` of an adapter is its Linux device number).
  const ids = kind === 'string';
  if (last === 'source' && p.endsWith('epg.source') && ids) return { list: 'epg-sources', noun: 'EPG source' };
  if (last === 'channel' && p.includes('epg') && ids) return { list: 'epg-channels', noun: 'channel', free: true };
  if (last === 'backend' && ids) return { list: 'auth-backends', noun: 'access backend', clearable: true };
  if (last === 'multiplex' && ids) return { list: 'mux-ids', noun: 'multiplex' };
  if (last === 'adapter' && ids) return { list: 'dvb-adapters', noun: 'adapter' };
  if (last === 'stream' && ids) return { list: 'stream-ids', noun: 'stream' };
  if (last === 'source' && p === 'transcoders.source' && ids) return { list: 'stream-ids', noun: 'source stream' };
  if (last === 'profile' && p === 'transcoders.profile' && ids) return { list: 'transcode-profile-ids', noun: 'profile', clearable: true };
  if (last === 'transcoder' && p.includes('inputs') && ids) return { list: 'transcoder-ids', noun: 'transcoder' };
  if (p.endsWith('cas.id') && ids) return { list: 'cas-ids', noun: 'CA system' };
  if (last === 'pnr' && p.includes('inputs') && kind === 'integer') return { list: 'dvb-pnrs', noun: 'service', free: true, numeric: true };
  return null;
}

type Row = Record<string, unknown>;
const rows = (v: unknown): Row[] => (Array.isArray(v) ? (v as Row[]) : []);
const text = (v: unknown): string | undefined => (typeof v === 'string' && v !== '' ? v : undefined);

/** What an EPG source reads from, for the secondary text of its option. */
export function epgSourceDetail(s: Row): string {
  const kind = text(s.type) ?? 'xmltv';
  const from = text(s.url) ?? text(s.path) ?? text(s.stream) ?? text(s.adapter);
  return from ? `${kind} · ${from}` : kind;
}

/** The ids (with a secondary text) a named list holds in `cfg`, the config as the dashboard shows it. */
export function refOptions(name: string, cfg: unknown): Choice[] {
  const c = (cfg ?? {}) as Record<string, unknown>;
  const byId = (list: unknown, detail: (r: Row) => string | undefined, key = 'id'): Choice[] =>
    rows(list)
      .map((r) => ({ value: text(r[key]) ?? '', detail: detail(r) }))
      .filter((o) => o.value !== '');
  switch (name) {
    case 'epg-sources':
      return byId((c.epg as Row | undefined)?.sources, epgSourceDetail);
    case 'stream-ids':
      return byId(c.streams, (r) => text(r.name));
    case 'transcode-profile-ids':
      return byId(c.transcode_profiles, (r) => text(r.description));
    case 'transcoder-ids':
      return byId(c.transcoders, (r) => text(r.source));
    case 'mux-ids':
      return byId(c.multiplexes, (r) => text(r.name));
    case 'dvb-adapters':
      return byId(c.adapters, (r) => [text(r.name), text((r.tune as Row | undefined)?.system)].filter(Boolean).join(' · ') || undefined);
    case 'link-upstreams':
      return byId((c.link as Row | undefined)?.upstreams, (r) => text(r.url));
    case 'softcam-ids':
      return byId(c.softcam, (r) => text(r.type) ?? text(r.host));
    case 'cas-ids':
      return byId(c.cas, (r) => text(r.name) ?? text(r.type));
    case 'auth-backends':
      return byId((c.auth as Row | undefined)?.backends, (r) => text(r.type));
    case 'tag-ids': {
      const seen = new Set<string>();
      for (const s of rows(c.streams)) for (const t of ((s.tags as string[] | undefined) ?? [])) seen.add(t);
      return [...seen].sort().map((value) => ({ value }));
    }
    default:
      return [];
  }
}

const SLUG = /[^a-z0-9]+/g;
const slug = (s: string) => s.toLowerCase().replace(SLUG, '-').replace(/^-+|-+$/g, '');

/** Whether a typed value looks like an XMLTV URL or a file path. */
export function looksLikeSource(value: string): boolean {
  const v = value.trim();
  return /^https?:\/\/\S+$/i.test(v) || /^(\/|~\/|\.\.?\/)\S*/.test(v) || /\.(xml|xmltv)(\.gz)?$/i.test(v);
}

/** A readable, unique id for a new EPG source from its URL or path (`zenders-wholesale-iptv-nl-npo1`). */
export function sourceIdFor(value: string, taken: Iterable<string>): string {
  const v = value.trim();
  let base = '';
  try {
    const u = new URL(v);
    const file = u.pathname.split('/').filter(Boolean).pop() ?? '';
    base = slug(`${u.hostname.replace(/^www\./, '')} ${file.replace(/\.(xml|xmltv)(\.gz)?$/i, '')}`);
  } catch {
    const file = v.split(/[\\/]/).filter(Boolean).pop() ?? '';
    base = slug(file.replace(/\.(xml|xmltv)(\.gz)?$/i, ''));
  }
  base = (base || 'epg').slice(0, 56);
  const used = new Set(taken);
  let id = base;
  for (let n = 2; used.has(id); n += 1) id = `${base}-${n}`;
  return id;
}
