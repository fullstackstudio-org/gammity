// What the Optimize page decides about a report of GET /system/optimize: the summary line, the
// order of the checks inside a category, and which words of a fix text are web addresses. No
// imports besides types: the unit tests load this file directly.
import type { OptimizeCategory as CheckCategory, OptimizeCheck as Check, OptimizeStatus as CheckStatus, OptimizeSummary } from './api-types';

/** The groups of the page, in order, with the heading each gets. */
export const CATEGORIES: { key: CheckCategory; title: string; intro: string }[] = [
  { key: 'network', title: 'Network', intro: 'Socket buffers, queues, interfaces and multicast.' },
  { key: 'system', title: 'System', intro: 'File limits, time, disks, memory and the CPU.' },
  { key: 'gpu', title: 'GPU and transcoding', intro: 'ffmpeg, encoders, NVIDIA and VAAPI hardware.' },
  { key: 'dvb', title: 'DVB', intro: 'Adapters, drivers and firmware.' },
];

/** What each status is called on the page (shape and word, never colour alone). */
export const STATUS_WORD: Record<CheckStatus, string> = {
  ok: 'OK',
  warn: 'Warning',
  fail: 'Problem',
  info: 'Note',
  unknown: 'Not checked',
};

/** The most urgent first; a row that is fine goes last. */
const URGENCY: Record<CheckStatus, number> = { fail: 0, warn: 1, info: 2, unknown: 3, ok: 4 };

/** `1 problem`, `2 warnings`: the count with the right noun. */
function count(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** The line above the checks: `12 ok, 3 warnings, 1 problem`; the notes and unchecked ones after it. */
export function summaryLine(s: OptimizeSummary): string {
  const parts = [`${s.ok} ok`, count(s.warn, 'warning', 'warnings'), count(s.fail, 'problem', 'problems')];
  const rest: string[] = [];
  if (s.info > 0) rest.push(count(s.info, 'note', 'notes'));
  if (s.unknown > 0) rest.push(`${s.unknown} not checked`);
  return rest.length > 0 ? `${parts.join(', ')} (${rest.join(', ')})` : parts.join(', ');
}

/** The worst status of the report: what the line above the checks should look like. */
export function overall(s: OptimizeSummary): 'fail' | 'warn' | 'ok' {
  if (s.fail > 0) return 'fail';
  if (s.warn > 0) return 'warn';
  return 'ok';
}

/** The checks of one category with the ones that need attention first; the server's order otherwise. */
export function inCategory(checks: Check[], category: CheckCategory): Check[] {
  return checks
    .map((check, index) => ({ check, index }))
    .filter((e) => e.check.category === category)
    .sort((a, b) => URGENCY[a.check.status] - URGENCY[b.check.status] || a.index - b.index)
    .map((e) => e.check);
}

/** How many checks of a category need attention (problems and warnings). */
export function attention(checks: Check[], category: CheckCategory): number {
  return checks.filter((c) => c.category === category && (c.status === 'fail' || c.status === 'warn')).length;
}

/** A piece of a text: plain, or a web address to show as a link. */
export interface Piece {
  text: string;
  href?: string;
}

const URL_RE = /https?:\/\/[^\s<>"')]+[^\s<>"').,;:!?]/g;

/** Splits `text` so that its http(s) addresses can be links; nothing else is ever turned into markup. */
export function linkify(text: string): Piece[] {
  const pieces: Piece[] = [];
  let at = 0;
  for (const m of text.matchAll(URL_RE)) {
    const start = m.index ?? 0;
    if (start > at) pieces.push({ text: text.slice(at, start) });
    pieces.push({ text: m[0], href: m[0] });
    at = start + m[0].length;
  }
  if (at < text.length) pieces.push({ text: text.slice(at) });
  return pieces;
}

/** Whether a check shows a "current -> recommended" pair (it has a recommended value and could be read). */
export function showsRecommended(check: Check): boolean {
  return check.recommended != null && check.status !== 'unknown';
}
