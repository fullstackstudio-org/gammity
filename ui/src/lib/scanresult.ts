// Pure helpers of a scan result: the transponder list (labels, sorting, counts, what already
// receives it), the search across every transponder, which services are already a stream, and the
// CSV export. No Svelte, no network, so they run under `npm run test:unit`.

import type { AdapterScan, ScanServiceInfo, ScanTransponderInfo } from './api-types';
import { filterServices, kindOf, type ServiceFilter } from './scankind.ts';

/** The adapter facts this module needs (a row of `live.adapters`). */
export interface AdapterFact {
  id: string;
  tune: string;
  enabled: boolean;
}

/** The part of a stream config this module reads: its inputs. */
export interface StreamFact {
  inputs?: { type: string; adapter?: unknown; pnr?: unknown }[];
}

const MOD: Record<string, string> = {
  qpsk: 'QPSK',
  '8psk': '8PSK',
  '16apsk': '16APSK',
  '32apsk': '32APSK',
  qam16: '16-QAM',
  qam32: '32-QAM',
  qam64: '64-QAM',
  qam128: '128-QAM',
  qam256: '256-QAM',
  qam_16: '16-QAM',
  qam_64: '64-QAM',
  qam_256: '256-QAM',
};

const SYSTEM: Record<string, string> = { dvbs: 'DVB-S', dvbs2: 'DVB-S2', dvbt: 'DVB-T', dvbt2: 'DVB-T2', dvbc: 'DVB-C' };

export const systemName = (system: string): string => SYSTEM[system] ?? system.toUpperCase();

const nf = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 3, useGrouping: false });

/** The numbers of a tuning, as a loose record (the shape differs per delivery system). */
export function tuneFacts(tune: ScanTransponderInfo['tune']): {
  system: string;
  frequency: number;
  symbolRate: number | null;
  bandwidth: number | null;
  modulation: string;
  polarization: string;
} {
  const t = tune as Record<string, unknown>;
  const mod = typeof t.modulation === 'string' && t.modulation !== 'auto' ? (MOD[t.modulation] ?? t.modulation) : '';
  return {
    system: String(t.system ?? ''),
    frequency: typeof t.frequency_mhz === 'number' ? t.frequency_mhz : 0,
    symbolRate: typeof t.symbol_rate === 'number' ? t.symbol_rate : null,
    bandwidth: typeof t.bandwidth_mhz === 'number' ? t.bandwidth_mhz : null,
    modulation: mod,
    polarization: typeof t.polarization === 'string' ? t.polarization.toUpperCase() : '',
  };
}

/** "290 MHz · 6900 kS/s · 256-QAM", "11778 MHz V · 27500 kS/s", "474 MHz · 8 MHz wide". */
export function tuneLabel(tune: ScanTransponderInfo['tune']): string {
  const f = tuneFacts(tune);
  const parts = [`${nf.format(f.frequency)} MHz${f.polarization ? ` ${f.polarization}` : ''}`];
  if (f.symbolRate !== null) parts.push(`${nf.format(f.symbolRate)} kS/s`);
  if (f.bandwidth !== null) parts.push(`${nf.format(f.bandwidth)} MHz wide`);
  if (f.modulation) parts.push(f.modulation);
  return parts.join(' · ');
}

const POL_ORDER: Record<string, number> = { H: 0, V: 1, L: 2, R: 3 };

/** Ascending frequency, then polarisation, then symbol rate; ties keep scan order. */
export function compareTune(a: ScanTransponderInfo['tune'], b: ScanTransponderInfo['tune']): number {
  const x = tuneFacts(a);
  const y = tuneFacts(b);
  return (
    x.frequency - y.frequency ||
    (POL_ORDER[x.polarization] ?? 9) - (POL_ORDER[y.polarization] ?? 9) ||
    (x.symbolRate ?? 0) - (y.symbolRate ?? 0)
  );
}

/** Every enabled adapter whose own tuning is the transponder described by `summary`. */
export function holdersOf(summary: string, adapters: AdapterFact[]): string[] {
  return adapters.filter((a) => a.enabled && a.tune === summary).map((a) => a.id);
}

/** The streams that read a program from one of `holders`: program number to stream id. */
export function streamsOn(holders: string[], streams: Record<string, StreamFact>): Map<number, string> {
  const out = new Map<number, string>();
  if (holders.length === 0) return out;
  for (const [id, cfg] of Object.entries(streams)) {
    for (const input of cfg.inputs ?? []) {
      if (input.type === 'dvb' && typeof input.adapter === 'string' && holders.includes(input.adapter) && typeof input.pnr === 'number') {
        if (!out.has(input.pnr)) out.set(input.pnr, id);
      }
    }
  }
  return out;
}

/** One transponder of a result, with the numbers the list shows. */
export interface TransponderRow {
  /** Index in `scan.transponders` (what the server API calls `transponder`). */
  index: number;
  t: ScanTransponderInfo;
  label: string;
  services: number;
  tv: number;
  radio: number;
  free: number;
  scrambled: number;
  /** Adapters (other than the scanning one, which has `own`) tuned here. */
  holders: string[];
  /** The scanning adapter is tuned here. */
  own: boolean;
  /** Every adapter tuned here, the scanning one first when it is. */
  tunedOn: string[];
  /** Services of it that already are a stream: program number to stream id. */
  inStreams: Map<number, string>;
}

/** The transponders that have services, with their counts and who receives them. */
export function transponderRows(scan: AdapterScan, adapters: AdapterFact[], streams: Record<string, StreamFact>): TransponderRow[] {
  const out: TransponderRow[] = [];
  scan.transponders.forEach((t, index) => {
    if (t.services.length === 0) return;
    const all = holdersOf(t.summary, adapters);
    const holders = all.filter((id) => id !== scan.adapter);
    const own = t.configured || all.includes(scan.adapter);
    out.push({
      index,
      t,
      label: tuneLabel(t.tune),
      services: t.services.length,
      tv: t.services.filter((s) => kindOf(s) === 'tv').length,
      radio: t.services.filter((s) => kindOf(s) === 'radio').length,
      free: t.services.filter((s) => !s.scrambled).length,
      scrambled: t.services.filter((s) => s.scrambled).length,
      holders,
      own,
      tunedOn: own ? [scan.adapter, ...holders] : holders,
      inStreams: streamsOn(own ? [...all, scan.adapter] : all, streams),
    });
  });
  return out;
}

export type TransponderSort = 'frequency' | 'services' | 'free' | 'status';

/** What the status column says, as sort rank: tuned by an adapter first. */
const statusRank = (r: TransponderRow) => (r.own ? 0 : r.holders.length > 0 ? 1 : 2);

export function sortTransponders(rows: TransponderRow[], key: TransponderSort, desc: boolean): TransponderRow[] {
  const by = (a: TransponderRow, b: TransponderRow): number => {
    switch (key) {
      case 'services':
        return a.services - b.services;
      case 'free':
        return a.free - b.free;
      case 'status':
        return statusRank(a) - statusRank(b);
      default:
        return 0;
    }
  };
  const sorted = rows.slice().sort((a, b) => (key === 'frequency' ? 0 : by(a, b)) || compareTune(a.t.tune, b.t.tune) || a.index - b.index);
  return desc ? sorted.reverse() : sorted;
}

/** A service found by the search, with the transponder it is on. */
export interface Hit {
  row: TransponderRow;
  service: ScanServiceInfo;
}

/** The services of every transponder that match the words (name, provider, service id, LCN) and the filters. */
export function searchAll(rows: TransponderRow[], query: string, filter: Omit<ServiceFilter, 'query'>): Hit[] {
  const out: Hit[] = [];
  for (const row of rows) {
    for (const service of filterServices(row.t.services, { ...filter, query })) out.push({ row, service });
  }
  return out;
}

// ---- CSV ------------------------------------------------------------------------------------

export const CSV_HEADER = [
  'Frequency (MHz)',
  'Symbol rate (kS/s)',
  'Bandwidth (MHz)',
  'Modulation',
  'Polarisation',
  'System',
  'Service name',
  'Provider',
  'Service id',
  'LCN',
  'Type',
  'Access',
  'CA systems',
  'Video streams',
  'Audio streams',
  'Tuned on adapters',
  'In stream',
];

/** One cell: quoted when needed, and a leading formula character is defused (names come from the air). */
export function csvCell(value: string | number | null | undefined): string {
  let s = value === null || value === undefined ? '' : String(value);
  if (/^[=+\-@\t\r]/.test(s) && typeof value === 'string') s = `'${s}`;
  return /[",\r\n;]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s;
}

const KIND_WORD = { tv: 'TV', radio: 'Radio', other: 'Data' } as const;

/** The CSV of services: UTF-8 with a byte order mark (Excel), CRLF line ends, one row per service. */
export function scanCsv(hits: Hit[]): string {
  const lines = [CSV_HEADER.map((c) => csvCell(c)).join(',')];
  for (const { row, service: s } of hits) {
    const f = tuneFacts(row.t.tune);
    lines.push(
      [
        f.frequency,
        f.symbolRate,
        f.bandwidth,
        f.modulation,
        f.polarization,
        systemName(f.system),
        s.name ?? '',
        s.provider ?? '',
        s.pnr,
        s.lcn ?? '',
        KIND_WORD[kindOf(s)],
        s.scrambled ? 'Scrambled' : 'Free',
        s.ca_system_ids.map((c) => `0x${c.toString(16).toUpperCase().padStart(4, '0')}`).join(' '),
        s.video,
        s.audio,
        row.tunedOn.join(' '),
        row.inStreams.get(s.pnr) ?? '',
      ]
        .map((c) => csvCell(c))
        .join(','),
    );
  }
  return `﻿${lines.join('\r\n')}\r\n`;
}

/** The frequencies a saved scan covered: `474 MHz`, `474 to 698 MHz`, or `-` when none. */
export function rangeLabel(min: number | null | undefined, max: number | null | undefined): string {
  if (min == null || max == null) return '-';
  return min === max ? `${nf.format(min)} MHz` : `${nf.format(min)} to ${nf.format(max)} MHz`;
}

/** `scan-c14-2026-12-03.csv` (the date of the scan, local time). */
export function csvName(adapter: string, whenMs: number): string {
  const d = new Date(whenMs);
  const p = (n: number) => String(n).padStart(2, '0');
  const safe = adapter.replace(/[^A-Za-z0-9_-]+/g, '-');
  return `scan-${safe}-${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}.csv`;
}

/** Every service of every listed transponder, in list order (ascending frequency). */
export function allHits(rows: TransponderRow[]): Hit[] {
  return sortTransponders(rows, 'frequency', false).flatMap((row) => row.t.services.map((service) => ({ row, service })));
}
