// Helpers of the gammity link pages: keys made in the browser, what a state means in words, the
// entries a drawer builds, and what an upstream's cached descriptor says. Pure data and small
// functions (no Svelte, no window state), so the unit tests load this file too.
//
// Keys: a link key is made here (`crypto.getRandomValues`, 32 bytes), shown once and written as a
// config value; the list the server sends back only ever has the redacted placeholder. Nothing in
// this file sends a key anywhere.

import type { LinkHints, LinkPeerView, LinkService, LinkStreamSummary, LinkTrack, LinkUpstreamCatalogue } from './api-types';
import type { MarkState } from './components/StatusMark.svelte';
import type { Choice } from './form/SearchableSelect.svelte';

/** What the server puts in place of a stored secret. */
export const REDACTED = '***';

/** A new link key: 32 random bytes as 64 hex digits (the server wants at least 32 characters). */
export function generateKey(random: (bytes: Uint8Array<ArrayBuffer>) => Uint8Array = (b) => globalThis.crypto.getRandomValues(b)): string {
  const bytes = random(new Uint8Array(new ArrayBuffer(32)));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/** Whether a typed key is acceptable: a secret of at least 32 characters, or an `${env:NAME}` reference. */
export function keyProblem(key: string): string | null {
  if (key === '') return 'Generate a key or enter one.';
  if (/^\$\{env:[A-Za-z_][A-Za-z0-9_]*\}$/.test(key)) return null;
  if (key === REDACTED) return null;
  if (key.length < 32) return 'A key is at least 32 characters long.';
  return null;
}

const ID = /^[a-z0-9_-]{1,64}$/;

/** A peer, upstream or rule id: lower case letters, digits, `_` and `-`. */
export function idProblem(id: string, taken: string[], what: string): string | null {
  if (id === '') return `Enter an id for the ${what}.`;
  if (!ID.test(id)) return 'Use lower case letters, digits, - and _ only.';
  if (taken.includes(id)) return `There is already a ${what} with this id.`;
  return null;
}

/** An address of a link listener: `https://host:port` (plain `http://` only when allowed), no path. */
export function urlProblem(url: string, allowPlaintext: boolean): string | null {
  if (url === '') return 'Enter the address of the other server.';
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return 'This is not an address. Use https://host:port.';
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') return 'Use an https:// address.';
  if (parsed.protocol === 'http:' && !allowPlaintext) return 'A plain http:// address needs "Allow plain HTTP" in the advanced settings.';
  if (parsed.username || parsed.password) return 'Leave out the user name and password.';
  if ((parsed.pathname !== '/' && parsed.pathname !== '') || parsed.search || parsed.hash) return 'Give the address only: https://host:port, without a path.';
  return null;
}

/** An upstream's state as a mark and a word that says what is wrong. */
export function upstreamMark(state: string): { mark: MarkState; label: string } {
  switch (state) {
    case 'up':
      return { mark: 'onair', label: 'Connected' };
    case 'connecting':
      return { mark: 'starting', label: 'Connecting' };
    case 'unauthorized':
      return { mark: 'error', label: 'Key refused' };
    case 'incompatible':
      return { mark: 'error', label: 'Incompatible version' };
    case 'down':
      return { mark: 'error', label: 'Unreachable' };
    default:
      return { mark: 'starting', label: state };
  }
}

/** A peer's state: off, an unusable key, pulling or waiting for the other server. */
export function peerMark(peer: Pick<LinkPeerView, 'enabled' | 'usable' | 'sessions'>): { mark: MarkState; label: string } {
  if (!peer.enabled) return { mark: 'off', label: 'Disabled' };
  if (!peer.usable) return { mark: 'error', label: 'Key unusable' };
  if (peer.sessions > 0) return { mark: 'onair', label: peer.sessions === 1 ? 'Pulling 1 stream' : `Pulling ${peer.sessions} streams` };
  return { mark: 'idle', label: 'Not pulling' };
}

/** The state of one `gammity` input of a stream. */
export function inputMark(state: string): { mark: MarkState; label: string } {
  switch (state) {
    case 'running':
      return { mark: 'onair', label: 'Running' };
    case 'connecting':
      return { mark: 'starting', label: 'Connecting' };
    case 'idle':
      return { mark: 'idle', label: 'Waiting' };
    case 'failed':
      return { mark: 'error', label: 'Failed' };
    default:
      return { mark: 'starting', label: state };
  }
}

/** A provider of an input: what it is worth now, in words. */
export function providerWord(state: string): string {
  switch (state) {
    case 'ready':
      return 'in use';
    case 'standby':
      return 'standby';
    case 'pending':
      return 'checking';
    case 'down':
      return 'unreachable';
    case 'unauthorized':
      return 'key refused';
    case 'incompatible':
      return 'incompatible';
    case 'missing':
      return 'does not offer it';
    case 'loop':
      return 'would loop back here';
    default:
      return state;
  }
}

/** What an upstream's clock differs by, for people: "2 s ahead", "in step". */
export function skewText(ms: number | null | undefined): string | null {
  if (ms === null || ms === undefined) return null;
  const abs = Math.abs(ms);
  if (abs < 500) return 'in step';
  const s = abs < 10_000 ? (abs / 1000).toFixed(1) : String(Math.round(abs / 1000));
  return `${s} s ${ms > 0 ? 'ahead' : 'behind'}`;
}

const SHARE_WORDS: Record<string, string> = {
  ts: 'Stream',
  meta: 'Name and details',
  epg: 'Guide',
  preview: 'Preview',
  dvr: 'Catch-up',
  dvr_mirror: 'Archive copy',
};

/** Every share, in the order the forms list them. */
export const SHARES = ['ts', 'meta', 'epg', 'preview', 'dvr', 'dvr_mirror'] as const;

/** The default share of a peer (the archive copy has to be named). */
export const DEFAULT_SHARE: string[] = ['ts', 'meta', 'epg', 'preview', 'dvr'];

/** One line per share: what the other server gets (the switch rows of the Add a peer dialog). */
export const SHARE_HINTS: Record<string, string> = {
  ts: 'The live stream itself: the picture and sound it plays or passes on.',
  meta: 'The stream name, category and tags.',
  epg: 'The programme guide of the stream.',
  preview: 'The small preview picture that refreshes now and then.',
  dvr: 'Playback of the recent archive (catch-up).',
  dvr_mirror: 'A byte-identical copy of the archive on the other server; off unless you want that.',
};

/** The ready-made choices of "What it may read": a preset is a fixed list of shares. */
export const SHARE_PRESETS: { id: 'everything' | 'live'; label: string; share: string[] }[] = [
  { id: 'everything', label: 'Everything', share: [...DEFAULT_SHARE] },
  { id: 'live', label: 'Live only', share: ['ts', 'meta', 'epg', 'preview'] },
];

/** Which preset `share` equals (order does not matter), or `custom`. */
export function sharePreset(share: string[]): 'everything' | 'live' | 'custom' {
  for (const p of SHARE_PRESETS) if (p.share.length === share.length && p.share.every((s) => share.includes(s))) return p.id;
  return 'custom';
}

export const shareWord = (s: string): string => SHARE_WORDS[s] ?? s;

/** Which streams a peer sees, in words. */
export function peerStreamsWord(streams: string): string {
  if (streams === 'all') return 'All streams';
  if (streams === 'selector') return 'Selected streams';
  return 'Streams with a link output';
}

/** What a derived or pulled stream does not get from the upstream: the facilities it does not share. */
export function notShared(summary: LinkStreamSummary | null | undefined): string[] {
  if (!summary) return [];
  const out: string[] = [];
  if (!summary.preview) out.push('preview');
  if (!summary.epg) out.push('guide');
  if (!summary.dvr) out.push('catch-up');
  return out;
}

/** "Preview not shared by the upstream" / "Preview and guide not shared by the upstream". */
export function notSharedText(missing: string[]): string | null {
  if (missing.length === 0) return null;
  const words = missing.length === 1 ? missing[0] : `${missing.slice(0, -1).join(', ')} and ${missing[missing.length - 1]}`;
  return `${words.charAt(0).toUpperCase()}${words.slice(1)} not shared by the upstream`;
}

function seconds(ms: number): string {
  const s = ms / 1000;
  return Number.isInteger(s) ? `${s} s` : `${s.toFixed(1)} s`;
}

/** The timing facts of the upstream as one line: "keyframes every 2 s, segments 6 s, on demand". */
export function hintsText(hints: LinkHints | null | undefined, onDemand: boolean): string | null {
  const parts: string[] = [];
  if (hints?.keyframe_interval_ms) parts.push(`keyframes every ${seconds(hints.keyframe_interval_ms)}`);
  if (hints?.segment_s) parts.push(`segments ${hints.segment_s} s`);
  if (hints?.cbr) parts.push('constant bit rate');
  parts.push(onDemand ? 'on demand' : 'always running');
  if (onDemand && hints?.start_s) parts.push(`starts in up to ${hints.start_s} s`);
  return parts.length > 0 ? parts.join(', ') : null;
}

const CODECS: Record<string, string> = { h264: 'H.264', hevc: 'HEVC', mpeg2video: 'MPEG-2', mpeg2: 'MPEG-2', aac: 'AAC', ac3: 'AC-3', eac3: 'E-AC-3', mp2: 'MP2', mp3: 'MP3', av1: 'AV1' };

export function codecWord(codec: string | undefined): string {
  return codec ? (CODECS[codec] ?? codec.toUpperCase()) : '?';
}

/** One track in words: "H.264 1920x1080 25 fps", "AAC eng". */
export function trackText(t: LinkTrack): string {
  const parts = [codecWord(t.codec)];
  if (t.width && t.height) parts.push(`${t.width}x${t.height}`);
  if (t.fps) parts.push(`${Math.round(t.fps * 100) / 100} fps`);
  if (t.language) parts.push(t.language);
  return parts.join(' ');
}

/** The service: its name and tracks, for the stream page. */
export function serviceText(service: LinkService | null | undefined): string | null {
  if (!service) return null;
  const tracks = (service.tracks ?? []).filter((t) => t.kind === 'video' || t.kind === 'audio').map(trackText);
  const head = service.name ?? (service.pnr !== null && service.pnr !== undefined ? `Service ${service.pnr}` : null);
  const all = [...(head ? [head] : []), ...(tracks.length > 0 ? [tracks.join(', ')] : [])];
  return all.length > 0 ? all.join(': ') : null;
}

/** The streams of the catalogues of the upstreams in `from`, filtered by the typed text, for the stream picker. */
export function catalogueChoices(pages: { upstream: string; page: LinkUpstreamCatalogue | null }[], query: string): Choice[] {
  const q = query.trim().toLowerCase();
  const seen = new Set<string>();
  const out: Choice[] = [];
  const many = pages.length > 1;
  for (const { upstream, page } of pages) {
    for (const e of page?.streams ?? []) {
      const id = e.id ?? '';
      if (id === '' || seen.has(id)) continue;
      const hay = [id, e.name ?? '', e.category ?? '', ...(e.tags ?? [])].join(' ').toLowerCase();
      if (q !== '' && !hay.includes(q)) continue;
      seen.add(id);
      const codecs = (e.codecs ?? []).map(codecWord).join(' ');
      out.push({
        value: id,
        title: e.name && e.name !== id ? `${e.name} (${id})` : id,
        detail: [many ? upstream : null, e.category, codecs || null, e.on_air === false ? 'off air' : null].filter(Boolean).join(' · ') || undefined,
        status: e.on_air === false ? 'off' : 'onair',
      });
    }
  }
  return out.slice(0, 200);
}

export interface Handover {
  /** `peer`: the other server gets an upstream entry; `upstream`: it gets a peer entry. */
  kind: 'peer' | 'upstream';
  /** The id of the entry that was made here. */
  id: string;
  /** The key, shown once. */
  key: string;
  /** The link id of this server (what the other server signs to). */
  linkId: string;
  /** For `peer`: the address of this server's link listener; for `upstream`: the address given. */
  url: string;
}

/**
 * What the other server needs, as lines of "label: value" and as the entry to put in its config.
 * It is only ever shown (and copied by the person); nothing here is sent anywhere.
 */
export function handoverFor(h: Handover): { lines: { label: string; value: string }[]; entry: Record<string, unknown>; where: string } {
  if (h.kind === 'peer') {
    return {
      lines: [
        { label: 'Address of this server', value: h.url },
        { label: 'Link id of this server', value: h.linkId },
        { label: 'Your peer id', value: h.id },
        { label: 'Key', value: h.key },
      ],
      // The entry for the other server's list of upstreams: its id is the link id of this server.
      entry: { id: h.linkId, url: h.url, peer: h.id, key: h.key },
      where: 'the upstreams of the other server',
    };
  }
  return {
    lines: [
      { label: 'Peer id to add', value: h.id },
      { label: 'Key', value: h.key },
    ],
    entry: { id: h.id, key: h.key },
    where: 'the peers of the other server',
  };
}

/** Turns an id list typed in a form into the selector of the config; absent when nothing is named. */
export function selectorOf(ids: string[], categories: string[], tags: string[]): { ids?: string[]; categories?: string[]; tags?: string[] } | undefined {
  const out: { ids?: string[]; categories?: string[]; tags?: string[] } = {};
  if (ids.length > 0) out.ids = ids;
  if (categories.length > 0) out.categories = categories;
  if (tags.length > 0) out.tags = tags;
  return Object.keys(out).length > 0 ? out : undefined;
}

/** The mirror rule's selector in words: "every stream", "3 streams by id, 1 category". */
export function selectorText(sel: { ids?: string[]; categories?: string[]; tags?: string[] } | null | undefined): string {
  if (!sel) return 'Every stream';
  const parts: string[] = [];
  if (sel.ids?.length) parts.push(`${sel.ids.length} by id`);
  if (sel.categories?.length) parts.push(`${sel.categories.length} ${sel.categories.length === 1 ? 'category' : 'categories'}`);
  if (sel.tags?.length) parts.push(`${sel.tags.length} ${sel.tags.length === 1 ? 'tag' : 'tags'}`);
  return parts.length > 0 ? `Streams matching ${parts.join(', ')}` : 'Every stream';
}

/**
 * The link of a config with every key replaced by a word, for the review dialog: a key that was
 * just made is shown as "new key", the stored ones keep the placeholder, and `${env:NAME}`
 * references stay readable. The body that is saved is never passed through this.
 */
export function maskKeys<T>(link: T): T {
  const walk = (v: unknown, key?: string): unknown => {
    if (Array.isArray(v)) return v.map((x) => walk(x));
    if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, walk(x, k)]));
    if ((key === 'key' || key === 'previous_key') && typeof v === 'string' && v !== REDACTED && !v.startsWith('${env:')) return '(new key)';
    return v;
  };
  return walk(link) as T;
}

/** Per-session bit rates from the byte counters of two updates (sessions that are new have none yet). */
export function ratesFrom(
  previous: Map<number, { bytes: number; at: number }>,
  sessions: { id: number; bytes: number }[],
  now: number,
): { rates: Map<number, number>; next: Map<number, { bytes: number; at: number }> } {
  const rates = new Map<number, number>();
  const next = new Map<number, { bytes: number; at: number }>();
  for (const s of sessions) {
    const before = previous.get(s.id);
    // Two counters closer than this say little about the rate: keep the older one as the base.
    if (before && now - before.at < MIN_RATE_WINDOW_MS) {
      next.set(s.id, before);
      continue;
    }
    if (before && s.bytes >= before.bytes) rates.set(s.id, ((s.bytes - before.bytes) * 8 * 1000) / (now - before.at));
    next.set(s.id, { bytes: s.bytes, at: now });
  }
  return { rates, next };
}

/** Counters of one pull closer together than this (ms) are not turned into a bit rate. */
export const MIN_RATE_WINDOW_MS = 400;

/** How far a copy of an archive is behind, to the second up to an hour: "34 s", "12 min 34 s", "2 h 5 min". */
export function lagText(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return m > 0 ? `${h} h ${m} min` : `${h} h`;
}
