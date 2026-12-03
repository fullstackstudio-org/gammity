// The PID selector builder: turns the choices of the popup (kind, codec, language, position) into
// selector text (`audio:aac:nld#0`) and lists what the live stream offers for each step. Pure
// functions (test/pidselect.test.ts); the grammar is docs/pid-selectors.md.
import type { SelectablePid } from './api-types';

/** What a selector can start with. `pid` stands for a plain PID number. */
export const KINDS = ['video', 'audio', 'subtitle', 'teletext', 'data', 'pmt', 'pcr', 'pid'] as const;
export type SelectorKind = (typeof KINDS)[number];

export const KIND_LABEL: Record<SelectorKind, string> = {
  video: 'Video',
  audio: 'Audio',
  subtitle: 'Subtitles',
  teletext: 'Teletext',
  data: 'Data',
  pmt: 'PMT',
  pcr: 'PCR',
  pid: 'PID number',
};

/** The kinds that take a codec, a language and a position after them. */
export const COMPOUND = new Set<SelectorKind>(['video', 'audio', 'subtitle', 'teletext', 'data']);

export interface Parts {
  kind: SelectorKind | '';
  codec: string;
  language: string;
  /** Counted from 0, as in the selector; '' for none. */
  position: string;
  /** The PID of kind `pid`. */
  pid: string;
}

export const emptyParts = (): Parts => ({ kind: '', codec: '', language: '', position: '', pid: '' });

/** The selector text of the chosen parts; '' while the kind is not chosen. */
export function buildSelector(p: Parts): string {
  if (p.kind === '') return '';
  if (p.kind === 'pid') return /^\d+$/.test(p.pid) ? p.pid : '';
  if (!COMPOUND.has(p.kind)) return p.kind;
  let out: string = p.kind;
  if (p.codec) out += `:${p.codec}`;
  if (p.language) out += `:${p.language}`;
  if (p.position !== '') out += `#${p.position}`;
  return out;
}

const streamsOf = (streams: SelectablePid[], kind: string) => streams.filter((s) => s.kind === kind);
const unique = (xs: (string | null | undefined)[]) => [...new Set(xs.filter((x): x is string => !!x))];

/** The codecs present live for a kind. */
export const codecsOf = (streams: SelectablePid[], kind: string): string[] => unique(streamsOf(streams, kind).map((s) => s.codec));

/** The languages present live for a kind (narrowed by the codec when one is chosen). */
export function languagesOf(streams: SelectablePid[], kind: string, codec = ''): string[] {
  return unique(streamsOf(streams, kind).filter((s) => !codec || s.codec === codec).map((s) => s.language?.toLowerCase()));
}

/** How many streams the parts before the position match now: positions are offered when this is above 1. */
export function matchCount(streams: SelectablePid[], p: Parts): number {
  return streamsOf(streams, p.kind)
    .filter((s) => !p.codec || s.codec === p.codec)
    .filter((s) => !p.language || s.language?.toLowerCase() === p.language).length;
}

/** The text of a live stream for quick picks: `221 — audio mp2 deu`. */
export const streamLine = (s: SelectablePid): string => `${s.pid} — ${[s.kind, s.codec, s.language].filter(Boolean).join(' ')}`;

/** Reads selector text back into parts (for what is typed by hand); null when it is not a compound selector. */
export function parseSelector(text: string): Parts | null {
  const t = text.trim().toLowerCase();
  if (/^\d+$/.test(t)) return { ...emptyParts(), kind: 'pid', pid: t };
  if (t === 'pmt' || t === 'pcr') return { ...emptyParts(), kind: t };
  const m = /^([a-z0-9]+)((?::[a-z0-9_.-]+)*)(?:#(\d+))?$/.exec(t);
  if (!m || !(KINDS as readonly string[]).includes(m[1]) || !COMPOUND.has(m[1] as SelectorKind)) return null;
  const out: Parts = { ...emptyParts(), kind: m[1] as SelectorKind, position: m[3] ?? '' };
  for (const word of m[2].split(':').filter(Boolean)) {
    if (/^[a-z]{3}$/.test(word) && !/^(aac|ac3|dts|mp1|mp2)$/.test(word)) out.language = word;
    else out.codec = word;
  }
  return out;
}

/** One alternative of a selector: the parts, or the text as typed when it is not a compound selector. */
export interface Alt {
  parts: Parts;
  raw: string | null;
}

/** Selector text with fallbacks (`a | b | c`) as rows; always at least one row. */
export function parseAlts(text: string): Alt[] {
  const pieces = text.split('|').map((x) => x.trim()).filter((x) => x !== '');
  if (pieces.length === 0) return [{ parts: emptyParts(), raw: null }];
  return pieces.map((x) => {
    const parts = parseSelector(x);
    return parts ? { parts, raw: null } : { parts: emptyParts(), raw: x };
  });
}

export const altText = (a: Alt): string => a.raw ?? buildSelector(a.parts);

/** The text of all rows, empty rows left out: `audio:aac:nld | audio:nld`. */
export const joinAlts = (alts: Alt[]): string => alts.map(altText).filter((x) => x !== '').join(' | ');
