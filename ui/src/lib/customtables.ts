// Custom PSI/SI tables (`processing.psi.custom_tables` of a stream, `custom_tables` of a
// multiplex): the words the list shows for an entry, and the text <-> entry conversion of the
// JSON editor. The encoding itself is the server's (POST /custom-tables/preview).

/** One custom table as the config holds it (loosely typed: the editor may hold anything). */
export interface CustomTableEntry {
  name?: string;
  enabled?: boolean;
  pid?: number;
  interval_ms?: number;
  mode?: 'add' | 'replace';
  table?: { type?: string; [key: string]: unknown };
  hex?: string[];
  base64?: string[];
}

const TYPE_WORDS: Record<string, string> = {
  pat: 'PAT',
  pmt: 'PMT',
  cat: 'CAT',
  nit: 'NIT',
  bat: 'BAT',
  sdt: 'SDT',
  eit: 'EIT',
  tdt: 'TDT',
  tot: 'TOT',
  ait: 'AIT',
  generic_long: 'Long section table',
  generic_short: 'Short section table',
};

/** Standard PIDs of the table types (the server applies the same defaults). */
const DEFAULT_PIDS: Record<string, number> = { pat: 0, cat: 1, nit: 16, bat: 17, sdt: 17, eit: 18, tdt: 20, tot: 20 };

/** What kind of table an entry is, in words: "SDT", "BAT", "Binary (2 sections)". */
export function tableKind(t: CustomTableEntry): string {
  if (t.table && typeof t.table.type === 'string') {
    const word = TYPE_WORDS[t.table.type] ?? t.table.type;
    if (t.table.type === 'nit' || t.table.type === 'sdt' || t.table.type === 'eit') {
      return t.table.actual === false ? `${word} other` : `${word} actual`;
    }
    return word;
  }
  const n = (t.hex?.length ?? 0) + (t.base64?.length ?? 0);
  if (n > 0) return `Binary (${n} ${n === 1 ? 'section' : 'sections'})`;
  return 'Empty';
}

/** The PID an entry goes out on, or undefined when it has none yet. */
export function tablePid(t: CustomTableEntry): number | undefined {
  if (typeof t.pid === 'number') return t.pid;
  const type = t.table?.type;
  return typeof type === 'string' ? DEFAULT_PIDS[type] : undefined;
}

/** The name of an entry for the list. */
export function tableLabel(t: CustomTableEntry, index: number): string {
  return t.name && t.name.trim() !== '' ? t.name : `Custom table ${index + 1}`;
}

/** A PID as decimal with its hexadecimal form: "17 (0x0011)". */
export function pidText(pid: number | undefined): string {
  if (pid === undefined) return 'no PID yet';
  return `${pid} (0x${pid.toString(16).padStart(4, '0')})`;
}

/** The facts line of a row: kind, PID, interval and mode. */
export function tableFacts(t: CustomTableEntry): string {
  const parts = [tableKind(t), `PID ${pidText(tablePid(t))}`];
  parts.push(typeof t.interval_ms === 'number' ? `every ${t.interval_ms} ms` : 'usual interval');
  if (t.mode === 'replace') parts.push('replaces the generated table');
  return parts.join(' · ');
}

/** The editor text of an entry. */
export function entryText(t: CustomTableEntry): string {
  return JSON.stringify(t, null, 2);
}

/** Parses editor text into an entry, or says why it is not one. */
export function parseEntry(text: string): { entry?: CustomTableEntry; error?: string } {
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch (e) {
    return { error: `Not valid JSON: ${(e as Error).message}` };
  }
  if (v === null || typeof v !== 'object' || Array.isArray(v)) return { error: 'A custom table is one JSON object.' };
  return { entry: v as CustomTableEntry };
}

/** A new entry to start from. */
export function blankEntry(): CustomTableEntry {
  return {
    name: 'My bouquet',
    table: {
      type: 'bat',
      bouquet_id: 1,
      descriptors: [{ type: 'bouquet_name', bouquet_name: 'My bouquet' }],
      transport_streams: [],
    },
  };
}

/**
 * The entry with its binary sections replaced by the decoded table (from the preview), keeping
 * the name, PID, interval, mode and on/off.
 */
export function withDecoded(t: CustomTableEntry, decoded: Record<string, unknown>): CustomTableEntry {
  const { hex: _hex, base64: _b64, ...rest } = t;
  return { ...rest, table: decoded as CustomTableEntry['table'] };
}

/** Bit rate in words. */
export function rateText(bps: number): string {
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(2)} Mbit/s`;
  if (bps >= 1000) return `${(bps / 1000).toFixed(1)} kbit/s`;
  return `${bps} bit/s`;
}

/**
 * The validation messages of a list of custom tables at `base` (`processing.psi.custom_tables`):
 * one string per entry (empty when it has none, the place inside the entry first) and the
 * messages of the list itself.
 */
export function entryProblems(
  issues: { path: string; message: string }[],
  base: string,
  count: number,
): { entries: string[]; list: string[] } {
  const entries = Array.from({ length: count }, () => [] as string[]);
  const list: string[] = [];
  for (const i of issues) {
    if (i.path === base) {
      list.push(i.message);
      continue;
    }
    const m = i.path.startsWith(`${base}[`) ? /^\[(\d+)\]\.?(.*)$/.exec(i.path.slice(base.length)) : null;
    if (!m) continue;
    const k = Number(m[1]);
    if (k < count) entries[k].push(m[2] ? `${m[2]}: ${i.message}` : i.message);
  }
  return { entries: entries.map((e) => e.join(' ')), list };
}
