// Suggestions for the Processing tab taken from what the input delivers now: the languages of the
// audio and subtitle tracks and the PIDs themselves. Pure functions (test/pidlangs.test.ts).
import type { AnalyzerInfo, InputInfo, PidRow } from './api-types';
import { codecName, languageName } from './mediainfo.ts';

export interface Suggestion {
  value: string;
  detail: string;
}

/** The analyzer of the input that is on air now: the active one, else the first that sees data. */
export function liveAnalyzer(inputs: InputInfo[] | undefined | null): AnalyzerInfo | null {
  const list = (inputs ?? []).filter((i) => i.analyzer && i.analyzer.pids.length > 0);
  return (list.find((i) => i.active) ?? list.find((i) => i.analyzer?.onair) ?? null)?.analyzer ?? null;
}

/** `German` for `deu`; empty when the code is unknown. */
function nameOf(code: string): string {
  const text = languageName(code);
  return text === code ? '' : text.replace(/\s*\([^)]*\)\s*$/, '');
}

const codecWord = (p: PidRow) => (p.codec ? codecName(p.codec.toLowerCase().replace(/[.\s-]/g, '')) : '');

/** Adds `what` to the suggestion of a language (several tracks can share a language). */
function add(into: Map<string, string[]>, language: string | null | undefined, what: string) {
  const code = (language ?? '').trim().toLowerCase();
  if (!/^[a-z]{3}$/.test(code)) return;
  const list = into.get(code) ?? [];
  if (!list.includes(what)) list.push(what);
  into.set(code, list);
}

function toSuggestions(map: Map<string, string[]>): Suggestion[] {
  return [...map].map(([code, what]) => {
    const name = nameOf(code);
    return { value: code, detail: `${name ? `${name} · ` : ''}${what.join('; ')}` };
  });
}

/** The languages of the audio tracks in the input, in stream order. */
export function audioLanguages(a: AnalyzerInfo | null | undefined): Suggestion[] {
  const map = new Map<string, string[]>();
  for (const p of a?.pids ?? []) {
    if (p.kind !== 'audio') continue;
    const codec = codecWord(p);
    add(map, p.language, `audio PID ${p.pid}${codec ? `, ${codec}` : ''}`);
  }
  return toSuggestions(map);
}

/** The languages of the subtitle and teletext tracks in the input, in stream order. */
export function subtitleLanguages(a: AnalyzerInfo | null | undefined): Suggestion[] {
  const map = new Map<string, string[]>();
  const seen = new Set<number>();
  for (const t of a?.subtitles ?? []) {
    seen.add(t.pid);
    if (t.kind === 'teletext') add(map, t.language, `teletext page ${t.page ?? '?'}`);
    else if (t.kind === 'dvb_subtitle') add(map, t.language, `subtitle PID ${t.pid}`);
    else add(map, t.language, `captions CC${t.channel ?? ''}`);
  }
  for (const p of a?.pids ?? []) {
    if ((p.kind !== 'subtitle' && p.kind !== 'teletext') || seen.has(p.pid)) continue;
    add(map, p.language, `${p.kind === 'teletext' ? 'teletext' : 'subtitle'} PID ${p.pid}`);
  }
  return toSuggestions(map);
}

/** The PIDs of the elementary streams (video, audio, subtitles, teletext) in the input. */
export function pidSuggestions(a: AnalyzerInfo | null | undefined): Suggestion[] {
  const out: Suggestion[] = [];
  for (const p of a?.pids ?? []) {
    if (p.kind !== 'video' && p.kind !== 'audio' && p.kind !== 'subtitle' && p.kind !== 'teletext') continue;
    const codec = codecWord(p);
    out.push({ value: String(p.pid), detail: [p.kind, codec, p.kind === 'audio' || p.kind === 'subtitle' ? p.language : ''].filter(Boolean).join(' ') });
  }
  return out;
}
