// ETSI TR 101 290 report helpers for the Analysis tab: the indicators per priority, the words
// and lamp of a state, and the CSV export. Pure functions (test/tr101290.test.ts); the report
// itself comes from `GET /streams/{id}/tr101290` or the WebSocket message `stream.tr101290`.
import type { Tr101290Indicator, Tr101290Report, Tr101290Status } from './api-types';

export const PRIORITIES = [1, 2, 3] as const;

/** What each priority is about, in a few words. */
export const PRIORITY_TITLES: Record<number, string> = {
  1: 'Priority 1: the stream can be decoded',
  2: 'Priority 2: continuous monitoring',
  3: 'Priority 3: DVB service information',
};

/** The indicators of `priority`, in report order. */
export function byPriority(report: Tr101290Report, priority: number): Tr101290Indicator[] {
  return report.indicators.filter((i) => i.priority === priority);
}

/** The word of a state. */
export function statusWord(status: Tr101290Status): string {
  switch (status) {
    case 'ok':
      return 'OK';
    case 'error':
      return 'Error';
    case 'not_present':
      return 'Not present';
    case 'not_applicable':
      return 'Not measured';
  }
}

/** The lamp of an indicator: red while in error, amber when it had errors since the counters started, green when clean, grey when not measured or absent. */
export function lampOf(i: Pick<Tr101290Indicator, 'status' | 'count'>): 'error' | 'degraded' | 'onair' | 'off' {
  if (i.status === 'error') return 'error';
  if (i.status === 'not_applicable' || i.status === 'not_present') return 'off';
  return i.count > 0 ? 'degraded' : 'onair';
}

/** The state of a whole priority: error now, errors earlier, or clean. */
export function priorityLamp(report: Tr101290Report, priority: number): 'error' | 'degraded' | 'onair' {
  const p = report.priorities.find((x) => x.priority === priority);
  if (!p) return 'onair';
  if (p.error) return 'error';
  return p.count > 0 ? 'degraded' : 'onair';
}

/** A CSV cell, quoted when needed; a leading `=`, `+`, `-` or `@` is defused for spreadsheets. */
export function csvCell(value: string | number | null | undefined): string {
  let s = value === null || value === undefined ? '' : String(value);
  if (/^[=+\-@]/.test(s)) s = `'${s}`;
  return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

const iso = (ms: number | null | undefined) => (ms === null || ms === undefined ? '' : new Date(ms).toISOString());

/** The report as CSV (the same columns as `GET /streams/{id}/tr101290?format=csv`). */
export function reportCsv(report: Tr101290Report, stream: string, input: string | null): string {
  const side = input === null ? 'output' : `input ${input}`;
  const head = 'stream,side,priority,number,indicator,group,status,count,last_1m,last_15m,last_1h,first,last';
  const rows = report.indicators.map((i) =>
    [csvCell(stream), csvCell(side), i.priority, i.number, i.name, i.group ?? '', i.status, i.count, i.last_1m, i.last_15m, i.last_1h, iso(i.first_ms), iso(i.last_ms)].join(','),
  );
  return [head, ...rows].join('\r\n') + '\r\n';
}

/** `tr101290-news.csv`, `tr101290-news-main.json`: safe file names. */
export function exportName(stream: string, input: string | null, ext: 'csv' | 'json'): string {
  const safe = (s: string) => s.replace(/[^A-Za-z0-9_-]/g, '_');
  return input === null ? `tr101290-${safe(stream)}.${ext}` : `tr101290-${safe(stream)}-${safe(input)}.${ext}`;
}
