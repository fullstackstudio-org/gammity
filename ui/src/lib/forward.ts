// Component filters (task 15L.13) as the "Forward downstream" panel sees them: which component
// kinds a stream's processing, an output's filter, the cluster filter and a link peer's filter
// let through. Mirrors the server's rules: a component passes a filter when it is not in
// `drop` and, with a `keep`, when `keep` names it; filters of several levels combine by
// intersection.

export interface Filter {
  drop?: string[];
  keep?: string[];
}

/** One row of the panel: a component kind and the names it stands for. */
export interface ForwardRow {
  key: string;
  label: string;
  /** The config names this row writes into a `drop` list (all of them at once). */
  names: string[];
  /** Other names that also remove it (`eit` removes `eit_pf`, `audio` every language, ...). */
  covered?: string[];
}

export const BASE_ROWS: ForwardRow[] = [
  { key: 'eit_pf', label: 'EPG now/next (EIT p/f)', names: ['eit_pf'], covered: ['eit'] },
  { key: 'eit_schedule', label: 'EPG schedule (EIT)', names: ['eit_schedule'], covered: ['eit'] },
  { key: 'scte35', label: 'Ad markers (SCTE-35)', names: ['scte35'] },
  { key: 'teletext', label: 'Teletext', names: ['teletext'] },
  { key: 'subtitle', label: 'Subtitles', names: ['subtitle'] },
  { key: 'ca', label: 'Conditional access (CA)', names: ['ca'], covered: ['cat'] },
  { key: 'time', label: 'Time (TDT/TOT)', names: ['tdt', 'tot'] },
  { key: 'nit', label: 'Network information (NIT)', names: ['nit'] },
];

/** The rows of a stream: the fixed kinds plus one per audio and subtitle language. */
export function forwardRows(audioLangs: string[], subtitleLangs: string[]): ForwardRow[] {
  const rows = [...BASE_ROWS];
  for (const l of audioLangs) {
    rows.push({ key: `audio:${l}`, label: `Audio ${l}`, names: [`audio:${l}`], covered: ['audio'] });
  }
  for (const l of subtitleLangs) {
    rows.push({ key: `subtitle:${l}`, label: `Subtitles ${l}`, names: [`subtitle:${l}`], covered: ['subtitle'] });
  }
  return rows;
}

const asFilter = (v: unknown): Filter => (v && typeof v === 'object' ? (v as Filter) : {});

function named(list: string[] | undefined, row: ForwardRow): boolean {
  if (!list) return false;
  return row.names.some((n) => list.includes(n)) || (row.covered ?? []).some((n) => list.includes(n));
}

/** Whether `row` passes `filter`. A row of several names (time) passes when one of them does. */
export function passes(filter: unknown, row: ForwardRow): boolean {
  const f = asFilter(filter);
  const drop = f.drop ?? [];
  const keep = f.keep ?? [];
  const one = (name: string): boolean => {
    const r: ForwardRow = { ...row, names: [name] };
    return !named(drop, r) && (keep.length === 0 || named(keep, r));
  };
  return row.names.some(one);
}

/** Whether the filter is a `keep` filter (the panel does not edit those). */
export function isKeep(filter: unknown): boolean {
  return (asFilter(filter).keep ?? []).length > 0;
}

/** The filter with `row` forwarded (`on`) or removed; `null` when it ends up empty. */
export function toggled(filter: unknown, row: ForwardRow, on: boolean): Filter | null {
  const f = asFilter(filter);
  let drop = (f.drop ?? []).filter((n) => !row.names.includes(n));
  if (on) {
    // Forwarding a part of a broader drop (`eit`): split it into what stays removed.
    for (const broad of row.covered ?? []) {
      if (drop.includes(broad)) {
        drop = drop.filter((n) => n !== broad);
        if (broad === 'eit') drop.push(row.key === 'eit_pf' ? 'eit_schedule' : 'eit_pf');
      }
    }
  } else {
    drop.push(...row.names);
  }
  const out: Filter = { ...f, drop };
  if (drop.length === 0) delete out.drop;
  return Object.keys(out).length === 0 ? null : out;
}

/** Whether the stream's own processing lets `row` through (what every output starts from). */
export function processingPasses(processing: unknown, hasEpg: boolean, row: ForwardRow): boolean {
  const p = (processing ?? {}) as {
    drop_pids?: unknown[];
    keep_pids?: unknown[];
    psi?: { eit?: string | null; nit?: string; cat?: string; tdt?: string };
    ca?: string;
    languages?: { audio?: string[]; subtitle?: string[] };
  };
  const drop = (p.drop_pids ?? []).map(String);
  const keep = (p.keep_pids ?? []).map(String);
  const sel = (name: string) => {
    const r: ForwardRow = { ...row, names: [name] };
    return !named(drop, r) && (keep.length === 0 || named(keep, r));
  };
  switch (row.key) {
    case 'eit_pf':
    case 'eit_schedule':
      return hasEpg || p.psi?.eit !== 'drop';
    case 'nit':
      return p.psi?.nit === 'pass';
    case 'ca':
      // `auto` strips CA data only behind a descrambling input; shown as passing.
      return p.ca !== 'strip';
    case 'time':
      return p.psi?.tdt !== 'drop';
    case 'scte35':
    case 'teletext':
    case 'subtitle':
      return sel(row.key);
    default: {
      if (!row.names.every(sel)) return false;
      const [kind, lang] = row.key.split(':');
      const prefs = kind === 'audio' ? p.languages?.audio : p.languages?.subtitle;
      return !prefs || prefs.length === 0 || prefs.includes(lang);
    }
  }
}
