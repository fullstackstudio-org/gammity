// The bulk editor of streams: which settings it offers, what the selected streams hold now (one
// common value or "mixed"), the operations it sends (the `edit` action of POST /bulk/streams) and
// a client-side run of those operations for the per-stream diff of the review. The server is the
// authority: it validates the paths and the values and resolves the placeholders the same way as
// `resolve` below (crates/gammity-api/src/routes/bulk_edit.rs).
//
// No Svelte imports: the Playwright tests load this file too.

import { stableJson } from './streamedit.ts';

type Obj = Record<string, unknown>;

export type OpKind = 'set' | 'unset' | 'add' | 'remove';

/** One operation of the `edit` action. */
export interface BulkOp {
  op: OpKind;
  target?: 'inputs' | 'outputs';
  match?: Obj;
  path?: string;
  value?: unknown;
}

export type SectionKey = 'outputs' | 'inputs' | 'processing' | 'epg' | 'access' | 'dvr' | 'metadata';

export const SECTIONS: { key: SectionKey; label: string; hint: string }[] = [
  { key: 'outputs', label: 'Outputs', hint: 'Change a setting of the outputs of a kind, add an output to every stream, or remove outputs.' },
  { key: 'inputs', label: 'Inputs & CAS', hint: 'Descrambling of the inputs: softcam, CI module, or follow the global setting.' },
  { key: 'processing', label: 'Processing', hint: 'PSI tables, TOT, and the PIDs that are dropped or kept.' },
  { key: 'epg', label: 'EPG', hint: 'Only streams that already have an EPG source take these (the others are refused).' },
  { key: 'access', label: 'Access', hint: 'Who may play the streams.' },
  { key: 'dvr', label: 'DVR', hint: 'Recording of the outgoing stream.' },
  { key: 'metadata', label: 'Metadata', hint: 'Text and pictures in playlists and the dashboard.' },
];

export type FieldKind = 'number' | 'text' | 'bool' | 'select' | 'pids' | 'list';

export interface FieldDef {
  key: string;
  section: SectionKey;
  /** Heading of a group of fields in the section (`UDP outputs`). */
  group?: string;
  label: string;
  hint?: string;
  /** Without `target` the field is a setting of the stream itself. */
  target?: 'inputs' | 'outputs';
  match?: Obj;
  path: string;
  kind: FieldKind;
  options?: { value: string; label: string }[];
  unit?: string;
  placeholder?: string;
  /** Text of the "back to default" choice. */
  reset?: string;
}

const yesNo = [
  { value: 'true', label: 'On' },
  { value: 'false', label: 'Off' },
];

const udp = { type: 'udp' };

export const FIELDS: FieldDef[] = [
  // Outputs
  { key: 'udp-cbr', section: 'outputs', group: 'UDP outputs', label: 'Constant bit rate', hint: 'Pads the output with filler packets up to this rate.', unit: 'kbit/s', target: 'outputs', match: udp, path: 'cbr_kbps', kind: 'number', reset: 'Off (no padding)' },
  { key: 'udp-cbr-buffer', section: 'outputs', group: 'UDP outputs', label: 'Smoothing delay', hint: 'How long the output buffers data to hold the constant rate.', unit: 'ms', target: 'outputs', match: udp, path: 'cbr_buffer_ms', kind: 'number', reset: 'Default' },
  { key: 'udp-ttl', section: 'outputs', group: 'UDP outputs', label: 'Multicast TTL', hint: 'How many routers a multicast packet may cross.', target: 'outputs', match: udp, path: 'ttl', kind: 'number', reset: 'Default' },
  { key: 'udp-ppd', section: 'outputs', group: 'UDP outputs', label: 'Packets per datagram', hint: 'Transport stream packets in one network packet; seven fill a standard one.', target: 'outputs', match: udp, path: 'packets_per_datagram', kind: 'number', reset: 'Default' },
  { key: 'udp-rtp', section: 'outputs', group: 'UDP outputs', label: 'Send as RTP', hint: 'Wraps the packets in RTP, for receivers that expect it.', target: 'outputs', match: udp, path: 'rtp', kind: 'bool', reset: 'Default (off)' },
  { key: 'udp-interface', section: 'outputs', group: 'UDP outputs', label: 'Network interface', hint: 'The network card the output leaves from.', target: 'outputs', match: udp, path: 'interface', kind: 'text', reset: 'Default' },
  { key: 'udp-enabled', section: 'outputs', group: 'UDP outputs', label: 'Outputs switched on', hint: 'Turns every UDP output of the streams on or off.', target: 'outputs', match: udp, path: 'enabled', kind: 'bool' },
  { key: 'http-max', section: 'outputs', group: 'HTTP-TS outputs', label: 'Most viewers at once', hint: 'Further viewers are refused.', target: 'outputs', match: { type: 'http_ts' }, path: 'max_clients', kind: 'number', reset: 'No limit' },
  { key: 'http-enabled', section: 'outputs', group: 'HTTP-TS outputs', label: 'Outputs switched on', hint: 'Turns every HTTP-TS output of the streams on or off.', target: 'outputs', match: { type: 'http_ts' }, path: 'enabled', kind: 'bool' },
  { key: 'hls-seg', section: 'outputs', group: 'HLS outputs', label: 'Segment length', unit: 's', target: 'outputs', match: { type: 'hls' }, path: 'segment_s', kind: 'number', reset: 'Default' },
  { key: 'hls-window', section: 'outputs', group: 'HLS outputs', label: 'Segments in the playlist', target: 'outputs', match: { type: 'hls' }, path: 'window', kind: 'number', reset: 'Default' },
  { key: 'hls-enabled', section: 'outputs', group: 'HLS outputs', label: 'Outputs switched on', hint: 'Turns every HLS output of the streams on or off.', target: 'outputs', match: { type: 'hls' }, path: 'enabled', kind: 'bool' },
  // Processing
  { key: 'psi-mode', section: 'processing', group: 'PSI', label: 'PSI tables', target: undefined, path: 'processing.psi.mode', kind: 'select', options: [{ value: 'regenerate', label: 'Regenerate' }, { value: 'passthrough', label: 'Pass through' }], reset: 'Default' },
  { key: 'psi-nit', section: 'processing', group: 'PSI', label: 'NIT', path: 'processing.psi.nit', kind: 'select', options: [{ value: 'pass', label: 'Pass' }, { value: 'drop', label: 'Drop' }], reset: 'Default' },
  { key: 'psi-eit', section: 'processing', group: 'PSI', label: 'EIT', path: 'processing.psi.eit', kind: 'select', options: [{ value: 'pass', label: 'Pass' }, { value: 'drop', label: 'Drop' }], reset: 'Default' },
  { key: 'psi-cat', section: 'processing', group: 'PSI', label: 'CAT', path: 'processing.psi.cat', kind: 'select', options: [{ value: 'pass', label: 'Pass' }, { value: 'drop', label: 'Drop' }], reset: 'Default' },
  { key: 'psi-tdt', section: 'processing', group: 'PSI', label: 'TDT', path: 'processing.psi.tdt', kind: 'select', options: [{ value: 'pass', label: 'Pass' }, { value: 'drop', label: 'Drop' }, { value: 'generate', label: 'Generate' }], reset: 'Default' },
  { key: 'ca', section: 'processing', group: 'Components', label: 'CA data (CAT, ECM, EMM)', path: 'processing.ca', kind: 'select', options: [{ value: 'auto', label: 'Automatic' }, { value: 'strip', label: 'Remove' }, { value: 'pass', label: 'Pass' }], reset: 'Default' },
  { key: 'drop-pids', section: 'processing', group: 'Components', label: 'Drop PIDs', hint: 'PIDs, separated by commas', path: 'processing.drop_pids', kind: 'pids', reset: 'None' },
  { key: 'keep-pids', section: 'processing', group: 'Components', label: 'Keep only PIDs', hint: 'PIDs, separated by commas', path: 'processing.keep_pids', kind: 'pids', reset: 'All' },
  // EPG
  { key: 'epg-schedule', section: 'epg', label: 'Schedule', path: 'epg.schedule', kind: 'bool', reset: 'Default' },
  { key: 'epg-pf', section: 'epg', label: 'Present and following', path: 'epg.present_following', kind: 'bool', reset: 'Default' },
  { key: 'epg-days', section: 'epg', label: 'Schedule days', path: 'epg.schedule_days', kind: 'number', reset: 'Default' },
  { key: 'epg-language', section: 'epg', label: 'Language', hint: 'Three letters, for example nld', path: 'epg.language', kind: 'text', reset: 'Default' },
  { key: 'epg-bitrate', section: 'epg', label: 'EIT bit rate limit', unit: 'kbit/s', path: 'epg.max_bitrate_kbps', kind: 'number', reset: 'No limit' },
  // Access
  { key: 'play-require', section: 'access', label: 'Who may play', path: 'play.require', kind: 'select', options: [{ value: 'none', label: 'Everyone' }, { value: 'user', label: 'Signed-in users or a token' }], reset: 'Follow the global policy' },
  { key: 'play-allow', section: 'access', label: 'Allowed addresses', hint: 'Addresses, networks or ranges, separated by commas', path: 'play.allow', kind: 'list', reset: 'No restriction' },
  { key: 'play-backend', section: 'access', label: 'Access backend', hint: 'The id of an access backend (Settings, Access)', path: 'play.backend', kind: 'text', reset: 'None' },
  // DVR
  { key: 'dvr-enabled', section: 'dvr', label: 'Recording', path: 'dvr.enabled', kind: 'bool' },
  { key: 'dvr-retention', section: 'dvr', label: 'Keep recordings', unit: 'hours', path: 'dvr.retention_h', kind: 'number', reset: 'Default' },
  { key: 'dvr-size', section: 'dvr', label: 'Archive size limit', unit: 'GB', path: 'dvr.max_size_gb', kind: 'number', reset: 'No limit' },
  { key: 'dvr-segment', section: 'dvr', label: 'Segment length', unit: 's', path: 'dvr.segment_s', kind: 'number', reset: 'Default' },
  // Metadata
  { key: 'category', section: 'metadata', label: 'Category', hint: 'The group in M3U playlists', path: 'category', kind: 'text', reset: 'No category' },
  { key: 'description', section: 'metadata', label: 'Description', hint: 'May use {stream.id}, {stream.name} and {n}', path: 'description', kind: 'text', reset: 'None' },
  { key: 'logo', section: 'metadata', label: 'Logo URL', hint: 'For example https://logos.example/{stream.id}.png', path: 'logo', kind: 'text', reset: 'None' },
  { key: 'tvg-id', section: 'metadata', label: 'Playlist channel id (tvg-id)', hint: 'May use {stream.id}', path: 'tvg_id', kind: 'text', reset: 'Default' },
];

// ---- what the streams hold now -------------------------------------------------------------

const obj = (v: unknown): Obj | undefined => (v && typeof v === 'object' && !Array.isArray(v) ? (v as Obj) : undefined);

export const valueAt = (root: unknown, path: string): unknown => {
  let node = root;
  for (const key of path.split('.')) {
    const o = obj(node);
    if (o === undefined) return undefined;
    node = o[key];
  }
  return node;
};

/** Whether `item` is selected by `match` (every key equal). */
export const selects = (item: unknown, match?: Obj): boolean => {
  const o = obj(item);
  if (!o) return false;
  return !match || Object.entries(match).every(([k, v]) => stableJson(o[k]) === stableJson(v));
};

export interface Observed {
  /** The distinct values (JSON text; `undefined` is the default) with how many items hold each. */
  values: { text: string; count: number }[];
  /** Streams that have nothing the field would change (no matching output, ...). */
  without: number;
  streams: number;
}

/** The items (or streams) that a field of the editor would change, in the selected streams. */
export function observe(config: unknown, ids: string[], target: 'inputs' | 'outputs' | undefined, match: Obj | undefined, path: string): Observed {
  const list = ((obj(config)?.streams ?? []) as Obj[]).filter((s) => ids.includes(String(s.id)));
  const counts = new Map<string, number>();
  let without = 0;
  const note = (v: unknown) => {
    const text = v === undefined ? 'undefined' : stableJson(v);
    counts.set(text, (counts.get(text) ?? 0) + 1);
  };
  for (const stream of list) {
    if (!target) {
      note(valueAt(stream, path));
      continue;
    }
    const items = ((stream[target] ?? []) as unknown[]).filter((i) => selects(i, match));
    if (items.length === 0) without += 1;
    for (const item of items) note(valueAt(item, path));
  }
  return { values: [...counts].map(([text, count]) => ({ text, count })), without, streams: list.length };
}

/** `6000`, `"hls"` -> `hls`, `undefined` -> `default`: a value as the editor shows it. */
export function showValue(text: string): string {
  if (text === 'undefined') return 'default';
  try {
    const v = JSON.parse(text) as unknown;
    if (typeof v === 'string') return v === '' ? 'empty' : v;
    if (Array.isArray(v)) return v.length === 0 ? 'none' : v.join(', ');
    if (v && typeof v === 'object') return JSON.stringify(v);
    return String(v);
  } catch {
    return text;
  }
}

/**
 * The line under a field: the common value, or "mixed (n values)". The streams without the thing
 * (no UDP output) are named too, unless the page says it once for the whole group (`missing` off).
 */
export function describeObserved(o: Observed, noun: string, missing = true): string {
  const miss = missing && o.without > 0 ? `; ${o.without} of ${o.streams} streams have no ${noun}` : '';
  if (o.values.length === 0) return missing && o.without > 0 ? `none of the ${o.streams} streams has a ${noun}` : '';
  if (o.values.length === 1) return `all ${showValue(o.values[0].text)}${miss}`;
  return `mixed (${o.values.length} values: ${o.values.map((v) => showValue(v.text)).join(', ')})${miss}`;
}

/** The sentence for a whole group of fields: which streams have nothing the group would change. */
export function groupMissing(o: Observed, noun: string): string {
  if (o.without === 0) return '';
  if (o.without >= o.streams) return o.streams === 1 ? `The stream has no ${noun}.` : `None of the ${o.streams} streams has a ${noun}.`;
  return `${o.without} of ${o.streams} streams have no ${noun}; they are skipped.`;
}

// ---- the operations ------------------------------------------------------------------------

export type Mode = 'keep' | 'set' | 'unset';
export interface FieldState {
  mode: Mode;
  /** The text of the input, or `true`/`false` for a choice. */
  value: string;
}

/** The value of a field as it goes in an operation, or an error text. */
export function valueOf(def: FieldDef, state: FieldState): { value?: unknown; error?: string } {
  const text = state.value.trim();
  switch (def.kind) {
    case 'bool':
      return text === 'true' || text === 'false' ? { value: text === 'true' } : { error: 'Pick on or off' };
    case 'number': {
      if (text === '') return { error: 'Enter a number' };
      if (/^\{.*\}$/.test(text)) return { value: text };
      const n = Number(text);
      return Number.isFinite(n) ? { value: n } : { error: 'Enter a number' };
    }
    case 'select':
      return text === '' ? { error: 'Pick a value' } : { value: text };
    case 'text':
      return text === '' ? { error: 'Enter a value (or pick "back to default")' } : { value: text };
    case 'pids':
    case 'list': {
      const items = text.split(/[,\s]+/).filter(Boolean);
      if (def.kind === 'list') return { value: items };
      const nums = items.map(Number);
      return nums.every((n) => Number.isInteger(n) && n >= 0 && n <= 8191) ? { value: nums } : { error: 'PIDs are numbers from 0 to 8191' };
    }
  }
}

/** The operation of one field, or `undefined` when it is left alone. */
export function opOf(def: FieldDef, state: FieldState): { op?: BulkOp; error?: string } {
  if (state.mode === 'keep') return {};
  const base = { ...(def.target ? { target: def.target } : {}), ...(def.match ? { match: def.match } : {}), path: def.path };
  if (state.mode === 'unset') return { op: { op: 'unset', ...base } };
  const v = valueOf(def, state);
  return v.error ? { error: `${def.label}: ${v.error}` } : { op: { op: 'set', ...base, value: v.value } };
}

// ---- placeholders and a client-side run ----------------------------------------------------

interface Ctx {
  id: string;
  name: string;
  n: number;
}

/** `{stream.id}`, `{stream.name}`, `{n}` and sums with an `n` term, like the server resolves them. */
export function resolve(value: unknown, ctx: Ctx, siblings: Obj = {}): unknown {
  if (typeof value === 'string') return resolveString(value, ctx, siblings);
  if (Array.isArray(value)) return value.map((v) => resolve(v, ctx, siblings));
  const o = obj(value);
  if (o) return Object.fromEntries(Object.entries(o).map(([k, v]) => [k, resolve(v, ctx, obj(v) ?? siblings)]));
  return value;
}

function evaluate(expr: string, ctx: Ctx, siblings: Obj): string | number | undefined {
  const e = expr.trim();
  if (e === 'stream.id') return ctx.id;
  if (e === 'stream.name') return ctx.name;
  if (!/^[A-Za-z0-9_+\- ]+$/.test(e)) return undefined;
  const terms: [number, string][] = [];
  let sign = 1;
  let word = '';
  const flush = () => {
    if (word.trim()) terms.push([sign, word.trim()]);
    word = '';
  };
  for (const ch of e) {
    if (ch === '+' || ch === '-') {
      flush();
      sign = ch === '+' ? 1 : -1;
    } else word += ch;
  }
  flush();
  if (!terms.some(([, t]) => t === 'n')) return undefined;
  let sum = 0;
  for (const [s, t] of terms) {
    const v = t === 'n' ? ctx.n : /^\d+$/.test(t) ? Number(t) : typeof siblings[t] === 'number' ? (siblings[t] as number) : NaN;
    if (Number.isNaN(v)) return undefined;
    sum += s * v;
  }
  return sum;
}

function resolveString(s: string, ctx: Ctx, siblings: Obj): unknown {
  let count = 0;
  let last: string | number | undefined;
  const out = s.replace(/\{([^{}]*)\}/g, (all, expr: string) => {
    const r = evaluate(expr, ctx, siblings);
    if (r === undefined) return all;
    count += 1;
    last = r;
    return String(r);
  });
  if (count === 1 && typeof last === 'number' && /^\{[^{}]*\}$/.test(s)) return last;
  return out;
}

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;

function parentOf(root: unknown, segments: string[]): Obj {
  let node: unknown = root;
  for (const s of segments.slice(0, -1)) node = obj(node)?.[s];
  return obj(node) ?? {};
}

function setAt(root: Obj, segments: string[], value: unknown) {
  let node = root;
  segments.forEach((s, i) => {
    if (i === segments.length - 1) node[s] = value;
    else {
      if (!obj(node[s])) node[s] = {};
      node = node[s] as Obj;
    }
  });
}

function unsetAt(root: Obj, segments: string[]) {
  let node: Obj | undefined = root;
  for (const s of segments.slice(0, -1)) node = obj(node?.[s]);
  if (node) delete node[segments[segments.length - 1]];
}

/** Runs the operations on a copy of `stream`, as the server will (without its validation). */
export function applyOps(stream: Obj, ops: BulkOp[], ctx: Ctx): Obj {
  const next = clone(stream);
  for (const op of ops) {
    const segments = (op.path ?? '').split('.');
    if (!op.target) {
      if (op.op === 'set') setAt(next, segments, resolve(op.value, ctx, parentOf(next, segments)));
      else if (op.op === 'unset') unsetAt(next, segments);
      continue;
    }
    const items = ((next[op.target] ?? []) as Obj[]).slice();
    if (op.op === 'add') {
      const item = resolve(op.value, ctx, obj(op.value) ?? {}) as Obj;
      if (!items.some((i) => i.id === item.id)) items.push(item);
    } else if (op.op === 'remove') {
      const keep = items.filter((i) => !selects(i, op.match));
      items.length = 0;
      items.push(...keep);
    } else {
      for (const item of items.filter((i) => selects(i, op.match))) {
        if (op.op === 'set') setAt(item, segments, resolve(op.value, ctx, parentOf(item, segments)));
        else unsetAt(item, segments);
      }
    }
    if (items.length > 0 || next[op.target] !== undefined) next[op.target] = items;
  }
  return next;
}

export interface StreamPreview {
  id: string;
  before: string;
  after: string;
}

/** The streams the edit changes, each as text before and after (the whole stream, so the diff shows context). */
export function previewEdit(config: unknown, ids: string[], ops: BulkOp[]): StreamPreview[] {
  const streams = (obj(config)?.streams ?? []) as Obj[];
  const out: StreamPreview[] = [];
  ids.forEach((id, n) => {
    const stream = streams.find((s) => s.id === id);
    if (!stream) return;
    const name = typeof stream.name === 'string' && stream.name ? stream.name : id;
    const after = applyOps(stream, ops, { id, name, n });
    out.push({ id, before: stableJson(stream, 2), after: stableJson(after, 2) });
  });
  return out;
}
