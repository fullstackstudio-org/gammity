// "Common changes" of the bulk editor: a recipe is a small form that turns a few answers into
// operations of the `edit` action (or, for tags and turning streams on or off, into the existing
// bulk action). Nothing here talks to the server: the page sends the result through the same
// review as every other change.
//
// No Svelte imports: the unit tests load this file too (`npm run test:unit`).

import { resolve, type BulkOp } from './bulkedit.ts';
import { fallbackSkip, type FallbackSpec } from './bulkfallback.ts';
import { typeBase } from './ids.ts';

type Obj = Record<string, unknown>;

export type RecipeGroup = 'Previews' | 'Outputs' | 'Recording' | 'Inputs' | 'Guide and labels' | 'Cluster' | 'State';

export const RECIPE_GROUPS: RecipeGroup[] = ['Previews', 'Outputs', 'Recording', 'Inputs', 'Guide and labels', 'Cluster', 'State'];

export type RecipeFieldKind = 'text' | 'number' | 'select' | 'softcams' | 'tags' | 'epg-source' | 'media' | 'servers';

export interface RecipeField {
  key: string;
  label: string;
  kind: RecipeFieldKind;
  hint?: string;
  placeholder?: string;
  unit?: string;
  options?: { value: string; label: string }[];
  /** The value the form starts with. */
  initial?: string;
  /** Only shown while the function says so (the answers so far). */
  when?: (v: RecipeValues) => boolean;
}

/** The answers of a form: text for most fields, a list for softcams and tags. */
export type RecipeValues = Record<string, string | string[]>;

/** The bulk actions (besides `edit`) a recipe can ask for. */
export type ActionRequest =
  | { action: 'enable' | 'disable' }
  | { action: 'add_tags' | 'remove_tags' | 'set_tags'; tags: string[] }
  /** `fallback` goes to the server as it is; `spec` is the same change with the file's path, for the review. */
  | { action: 'set_fallback'; fallback: { kind: 'picture' | 'video' | 'none'; media?: string }; spec: FallbackSpec };

export interface RecipeResult {
  /** What the recipe changes, as `edit` operations. */
  operations?: BulkOp[];
  /** Or one of the plain bulk actions. */
  action?: ActionRequest;
  /** Why the form cannot be reviewed yet. */
  errors: string[];
  /** Streams the recipe leaves out before anything is sent, with the reason. */
  skip?: (stream: Obj) => string | undefined;
}

export interface RecipeContext {
  /** How many streams the change is for (after the streams that cannot be edited). */
  count: number;
}

export interface RecipeDef {
  key: string;
  group: RecipeGroup;
  /** The button on the page. */
  label: string;
  /** The title of the form. */
  title: string;
  /** One line under the title. */
  hint: string;
  fields: RecipeField[];
  build: (values: RecipeValues, ctx: RecipeContext) => RecipeResult;
}

const text = (v: RecipeValues, key: string): string => {
  const x = v[key];
  return (typeof x === 'string' ? x : '').trim();
};
const list = (v: RecipeValues, key: string): string[] => {
  const x = v[key];
  return Array.isArray(x) ? x : [];
};

const outputsOf = (stream: Obj): Obj[] => (Array.isArray(stream.outputs) ? (stream.outputs as Obj[]) : []);

/** An optional whole number: blank is "not given". */
function whole(v: RecipeValues, key: string, label: string, errors: string[], min = 1, max = Number.MAX_SAFE_INTEGER): number | undefined {
  const t = text(v, key);
  if (t === '') return undefined;
  const n = Number(t);
  if (!Number.isInteger(n) || n < min || n > max) {
    errors.push(`${label}: enter a whole number${max < Number.MAX_SAFE_INTEGER ? ` from ${min} to ${max}` : min > 0 ? ` of ${min} or more` : ''}`);
    return undefined;
  }
  return n;
}

/** The id field of an output of `type`: prefilled with the id the forms give a new output of that type (`hls`, `http`, `udp`). */
const idField = (type: string): RecipeField => ({
  key: 'id',
  label: 'Output id',
  kind: 'text',
  initial: typeBase(type),
  hint: 'The name of the output inside each stream. A stream that already has an output with this id is skipped.',
});

function needId(v: RecipeValues, errors: string[]): string {
  const id = text(v, 'id');
  if (id === '') errors.push('Output id: give the output a name');
  return id;
}

const remove = (type: string): RecipeResult => ({ operations: [{ op: 'remove', target: 'outputs', match: { type } }], errors: [] });

// ---- the UDP address and port of each stream ----------------------------------------------

/** The address as it goes in the operation: with `step` set to `address` the last number counts up per stream. */
export function addressTemplate(address: string, step: string): string {
  if (step !== 'address' || /\{.*\}/.test(address)) return address;
  const m = address.match(/^(\d+\.\d+\.\d+\.)(\d+)$/);
  return m ? `${m[1]}{${m[2]}+n}` : address;
}

export interface UdpRow {
  id: string;
  address: string;
  port: number;
  /** Why this destination cannot be used, when it cannot. */
  clash?: string;
}

/**
 * Where each stream would send to, and which destinations clash: with another stream of the
 * change or with an enabled UDP output that exists already. The server refuses a clash too (409
 * `output_clash`); this shows it before the review.
 */
export function udpPlan(config: unknown, ids: string[], v: RecipeValues, outputId = text(v, 'id')): UdpRow[] {
  const streams = ((config as { streams?: Obj[] } | null)?.streams ?? []) as Obj[];
  const step = text(v, 'step');
  const addr = addressTemplate(text(v, 'address'), step);
  const portText = text(v, 'port');
  const portTemplate = step === 'port' && /^\d+$/.test(portText) ? `{${portText}+n}` : portText;
  const taken = new Map<string, string>();
  for (const s of streams) {
    for (const o of outputsOf(s)) {
      if (o.type === 'udp' && o.enabled !== false) taken.set(`${String(o.address)}:${String(o.port)}`, String(s.id));
    }
  }
  const seen = new Map<string, string>();
  return ids.map((id, n) => {
    const stream = streams.find((s) => s.id === id);
    const name = typeof stream?.name === 'string' && stream.name ? stream.name : id;
    const ctx = { id, name, n };
    const address = String(resolve(addr, ctx));
    const port = Number(resolve(portTemplate, ctx));
    const key = `${address}:${port}`;
    const row: UdpRow = { id, address, port };
    const mine = stream ? outputsOf(stream).some((o) => o.id === outputId) : false;
    if (!mine) {
      const other = taken.get(key);
      if (other) row.clash = `${key} is used by ${other} already`;
      else if (seen.has(key)) row.clash = `${key} is also used by ${seen.get(key)}`;
    }
    if (!mine) seen.set(key, id);
    return row;
  });
}

// ---- the recipes --------------------------------------------------------------------------

const RECIPES_LIST: RecipeDef[] = [
  {
    key: 'preview-on',
    group: 'Previews',
    label: 'Turn previews on',
    title: 'Turn previews on',
    hint: 'Adds a preview picture output to every stream that has none. The pictures are made with ffmpeg on this server.',
    fields: [
      {
        key: 'mode',
        label: 'When pictures are made',
        kind: 'select',
        initial: 'enabled',
        options: [
          { value: 'enabled', label: 'Always, every few seconds' },
          { value: 'on_demand', label: 'Only when someone looks' },
        ],
      },
      { key: 'interval_s', label: 'Seconds between pictures', kind: 'text', unit: 's', placeholder: 'default', when: (v) => text(v, 'mode') !== 'on_demand' },
      { key: 'width', label: 'Picture width', kind: 'text', unit: 'pixels', placeholder: 'default' },
    ],
    build(v) {
      const errors: string[] = [];
      const item: Obj = { type: 'preview', id: typeBase('preview') };
      if (text(v, 'mode') === 'on_demand') item.mode = 'on_demand';
      const interval = text(v, 'mode') === 'on_demand' ? undefined : whole(v, 'interval_s', 'Seconds between pictures', errors, 1);
      if (interval !== undefined) item.interval_s = interval;
      const width = whole(v, 'width', 'Picture width', errors, 16, 4096);
      if (width !== undefined) item.width = width;
      return {
        operations: [{ op: 'add', target: 'outputs', value: item }],
        errors,
        skip: (stream) => {
          const has = outputsOf(stream).find((o) => o.type === 'preview');
          if (!has) return undefined;
          return has.enabled === false ? 'it has a preview output that is turned off' : 'it has a preview output already';
        },
      };
    },
  },
  {
    key: 'preview-off',
    group: 'Previews',
    label: 'Turn previews off',
    title: 'Turn previews off',
    hint: 'Removes the preview outputs of the streams. Streams without one are left alone.',
    fields: [],
    build: () => remove('preview'),
  },
  {
    key: 'hls-add',
    group: 'Outputs',
    label: 'Add an HLS output',
    title: 'Add an HLS output',
    hint: 'Every stream gets an HLS playlist with its own address.',
    fields: [
      idField('hls'),
      { key: 'segment_s', label: 'Segment length', kind: 'text', unit: 's', placeholder: 'default' },
      { key: 'window', label: 'Segments in the playlist', kind: 'text', placeholder: 'default' },
    ],
    build(v) {
      const errors: string[] = [];
      const item: Obj = { type: 'hls', id: needId(v, errors) };
      const seg = whole(v, 'segment_s', 'Segment length', errors);
      if (seg !== undefined) item.segment_s = seg;
      const win = whole(v, 'window', 'Segments in the playlist', errors);
      if (win !== undefined) item.window = win;
      return { operations: [{ op: 'add', target: 'outputs', value: item }], errors };
    },
  },
  {
    key: 'hls-remove',
    group: 'Outputs',
    label: 'Remove HLS outputs',
    title: 'Remove HLS outputs',
    hint: 'Removes every HLS output of the streams. Streams without one are left alone.',
    fields: [],
    build: () => remove('hls'),
  },
  {
    key: 'http-ts-add',
    group: 'Outputs',
    label: 'Add an HTTP-TS output',
    title: 'Add an HTTP-TS output',
    hint: 'Every stream gets a transport stream over HTTP.',
    fields: [
      idField('http_ts'),
      { key: 'path', label: 'URL path', kind: 'text', placeholder: '/live/{stream.id}', hint: 'Optional. Leave empty for the default address; {stream.id} is the id of each stream.' },
      { key: 'max_clients', label: 'Most viewers', kind: 'text', placeholder: 'no limit' },
    ],
    build(v) {
      const errors: string[] = [];
      const item: Obj = { type: 'http_ts', id: needId(v, errors) };
      if (text(v, 'path') !== '') item.path = text(v, 'path');
      const max = whole(v, 'max_clients', 'Most viewers', errors);
      if (max !== undefined) item.max_clients = max;
      return { operations: [{ op: 'add', target: 'outputs', value: item }], errors };
    },
  },
  {
    key: 'http-ts-remove',
    group: 'Outputs',
    label: 'Remove HTTP-TS outputs',
    title: 'Remove HTTP-TS outputs',
    hint: 'Removes every HTTP-TS output of the streams. Streams without one are left alone.',
    fields: [],
    build: () => remove('http_ts'),
  },
  {
    key: 'udp-add',
    group: 'Outputs',
    label: 'Add a UDP multicast output',
    title: 'Add a UDP multicast output',
    hint: 'Every stream gets its own destination: the port or the last number of the address counts up per stream.',
    fields: [
      idField('udp'),
      { key: 'address', label: 'Address', kind: 'text', placeholder: '239.1.0.1', hint: 'Or a pattern such as 239.1.0.{1+n}: n is the position of the stream, from 0.' },
      { key: 'port', label: 'Port', kind: 'text', placeholder: '5000' },
      {
        key: 'step',
        label: 'What counts up per stream',
        kind: 'select',
        initial: 'port',
        options: [
          { value: 'port', label: 'The port' },
          { value: 'address', label: 'The last number of the address' },
          { value: 'none', label: 'Nothing (the same destination for all)' },
        ],
      },
      { key: 'ttl', label: 'Multicast TTL', kind: 'text', placeholder: 'default' },
    ],
    build(v) {
      const errors: string[] = [];
      const step = text(v, 'step');
      const item: Obj = { type: 'udp', id: needId(v, errors) };
      const address = text(v, 'address');
      if (address === '') errors.push('Address: enter a multicast address');
      item.address = addressTemplate(address, step);
      const port = whole(v, 'port', 'Port', errors, 1, 65535);
      if (port === undefined && text(v, 'port') === '') errors.push('Port: enter a port');
      else if (port !== undefined) item.port = step === 'port' ? `{${port}+n}` : port;
      const ttl = whole(v, 'ttl', 'Multicast TTL', errors, 1, 255);
      if (ttl !== undefined) item.ttl = ttl;
      return { operations: [{ op: 'add', target: 'outputs', value: item }], errors };
    },
  },
  {
    key: 'dvr-on',
    group: 'Recording',
    label: 'Turn DVR recording on',
    title: 'Turn DVR recording on',
    hint: 'The streams are recorded; the archive is kept for the time you give.',
    fields: [
      { key: 'retention_h', label: 'Keep recordings', kind: 'text', unit: 'hours', placeholder: 'default' },
      { key: 'max_size_gb', label: 'Archive size limit per stream', kind: 'text', unit: 'GB', placeholder: 'no limit' },
    ],
    build(v) {
      const errors: string[] = [];
      const ops: BulkOp[] = [{ op: 'set', path: 'dvr.enabled', value: true }];
      const keep = whole(v, 'retention_h', 'Keep recordings', errors);
      if (keep !== undefined) ops.push({ op: 'set', path: 'dvr.retention_h', value: keep });
      const size = whole(v, 'max_size_gb', 'Archive size limit', errors);
      if (size !== undefined) ops.push({ op: 'set', path: 'dvr.max_size_gb', value: size });
      return { operations: ops, errors };
    },
  },
  {
    key: 'dvr-off',
    group: 'Recording',
    label: 'Turn DVR recording off',
    title: 'Turn DVR recording off',
    hint: 'Stops recording. The archive stays until its retention removes it.',
    fields: [],
    build: () => ({
      operations: [{ op: 'set', path: 'dvr.enabled', value: false }],
      errors: [],
      skip: (stream) => {
        const dvr = stream.dvr as Obj | undefined;
        if (!dvr) return 'it does not record';
        return dvr.enabled === false ? 'recording is off already' : undefined;
      },
    }),
  },
  {
    key: 'descramble',
    group: 'Inputs',
    label: 'Set descrambling',
    title: 'Set descrambling',
    hint: 'Which softcam or CI module opens the scrambled inputs. Without a setting of its own an input follows its adapter, then the global setting.',
    fields: [
      {
        key: 'scope',
        label: 'Inputs',
        kind: 'select',
        initial: 'dvb',
        options: [
          { value: 'dvb', label: 'DVB inputs' },
          { value: 'all', label: 'All inputs' },
        ],
      },
      {
        key: 'how',
        label: 'Descramble with',
        kind: 'select',
        initial: 'cam',
        options: [
          { value: 'cam', label: 'A softcam' },
          { value: 'ci', label: 'The CI module' },
          { value: 'none', label: 'Nothing (no descrambling)' },
          { value: 'follow', label: 'Follow the global setting' },
        ],
      },
      { key: 'cams', label: 'Softcams, in order', kind: 'softcams', when: (v) => text(v, 'how') === 'cam' },
    ],
    build(v) {
      const errors: string[] = [];
      const how = text(v, 'how');
      const base = { target: 'inputs' as const, ...(text(v, 'scope') === 'dvb' ? { match: { type: 'dvb' } } : {}), path: 'descramble' };
      if (how === 'follow') return { operations: [{ op: 'unset', ...base }], errors };
      if (how === 'cam') {
        const cams = list(v, 'cams');
        if (cams.length === 0) errors.push('Softcams: pick at least one softcam');
        return { operations: [{ op: 'set', ...base, value: { type: 'cam', cams } }], errors };
      }
      return { operations: [{ op: 'set', ...base, value: { type: how === 'ci' ? 'ci' : 'none' } }], errors };
    },
  },
  {
    key: 'fallback',
    group: 'Inputs',
    label: 'Set fallback',
    title: 'Set the fallback',
    hint: 'The picture or video a stream shows when all its other inputs fail: the last input of the stream. It replaces a fallback that is there already. Streams that are renditions of a transcoder are left out; put the fallback on their source stream.',
    fields: [
      {
        key: 'kind',
        label: 'Fallback',
        kind: 'select',
        initial: 'picture',
        options: [
          { value: 'picture', label: 'A picture' },
          { value: 'video', label: 'A video' },
          { value: 'none', label: 'None (remove the fallback)' },
        ],
      },
      { key: 'media', label: 'File from the media library', kind: 'media', when: (v) => text(v, 'kind') !== 'none' },
    ],
    build(v) {
      const errors: string[] = [];
      const kind = text(v, 'kind') as 'picture' | 'video' | 'none';
      if (kind === 'none') {
        const spec: FallbackSpec = { kind };
        return { action: { action: 'set_fallback', fallback: { kind }, spec }, errors, skip: (s) => fallbackSkip(s, spec) };
      }
      const media = text(v, 'media');
      if (media === '') errors.push(`File: choose a ${kind} from the library, or upload one`);
      const spec: FallbackSpec = { kind, path: text(v, 'media_path') };
      return {
        action: { action: 'set_fallback', fallback: { kind, media }, spec },
        errors,
        skip: (s) => fallbackSkip(s, spec),
      };
    },
  },
  {
    key: 'epg',
    group: 'Guide and labels',
    label: 'Set the EPG source',
    title: 'Set the EPG source',
    hint: 'Points every stream at a guide source and the channel in it. Use {stream.id} or {stream.name} when the channels are named like the streams.',
    fields: [
      { key: 'source', label: 'EPG source', kind: 'epg-source' },
      { key: 'channel', label: 'Channel in the source', kind: 'text', initial: '{stream.id}' },
      { key: 'xmltv_id', label: 'Channel id in exports', kind: 'text', placeholder: 'default', hint: 'Optional.' },
    ],
    build(v) {
      const errors: string[] = [];
      if (text(v, 'source') === '') errors.push('EPG source: pick a source');
      if (text(v, 'channel') === '') errors.push('Channel: enter the channel, for example {stream.id}');
      const ops: BulkOp[] = [
        { op: 'set', path: 'epg.source', value: text(v, 'source') },
        { op: 'set', path: 'epg.channel', value: text(v, 'channel') },
      ];
      if (text(v, 'xmltv_id') !== '') ops.push({ op: 'set', path: 'epg.xmltv_id', value: text(v, 'xmltv_id') });
      return { operations: ops, errors };
    },
  },
  {
    key: 'category',
    group: 'Guide and labels',
    label: 'Set the category',
    title: 'Set the category',
    hint: 'The group in the M3U playlists. Leave it empty to remove the category.',
    fields: [{ key: 'category', label: 'Category', kind: 'text', placeholder: 'No category' }],
    build(v) {
      const category = text(v, 'category');
      return { operations: [category === '' ? { op: 'unset', path: 'category' } : { op: 'set', path: 'category', value: category }], errors: [] };
    },
  },
  {
    key: 'tags',
    group: 'Guide and labels',
    label: 'Change the tags',
    title: 'Change the tags',
    hint: 'Add tags to the streams, remove them, or replace all tags.',
    fields: [
      {
        key: 'mode',
        label: 'What to do',
        kind: 'select',
        initial: 'add_tags',
        options: [
          { value: 'add_tags', label: 'Add these tags' },
          { value: 'remove_tags', label: 'Remove these tags' },
          { value: 'set_tags', label: 'Replace all tags with these' },
        ],
      },
      { key: 'tags', label: 'Tags', kind: 'tags' },
    ],
    build(v) {
      const tags = list(v, 'tags');
      const mode = text(v, 'mode') as 'add_tags' | 'remove_tags' | 'set_tags';
      return { action: { action: mode, tags }, errors: tags.length === 0 && mode !== 'set_tags' ? ['Tags: add at least one tag'] : [] };
    },
  },
  {
    key: 'align',
    group: 'Cluster',
    label: 'Align across servers',
    title: 'Align across servers',
    hint: 'Servers that carry the same channel play it at the same moment. Turn it on, change the delays, or turn it off.',
    fields: [
      {
        key: 'mode',
        label: 'What to do',
        kind: 'select',
        initial: 'on',
        options: [
          { value: 'on', label: 'Turn alignment on' },
          { value: 'change', label: 'Change the values of streams that align' },
          { value: 'off', label: 'Turn alignment off' },
        ],
      },
      {
        key: 'with',
        label: 'Align with',
        kind: 'select',
        initial: 'all',
        options: [
          { value: 'all', label: 'All servers that run the channel' },
          { value: 'pick', label: 'Only these servers and groups' },
        ],
        when: (v) => text(v, 'mode') === 'on',
      },
      { key: 'servers', label: 'Servers and groups', kind: 'servers', when: (v) => text(v, 'mode') === 'on' && text(v, 'with') === 'pick' },
      {
        key: 'min_s',
        label: 'Shortest delay',
        kind: 'text',
        unit: 's',
        placeholder: 'default',
        hint: 'The server that receives the channel last plays it with this delay. Leave empty to keep the default (or the value the stream has).',
        when: (v) => text(v, 'mode') !== 'off',
      },
      {
        key: 'max_s',
        label: 'Longest delay',
        kind: 'text',
        unit: 's',
        placeholder: 'default',
        hint: 'The most any server holds the channel to wait for the others.',
        when: (v) => text(v, 'mode') !== 'off',
      },
    ],
    build(v) {
      const errors: string[] = [];
      const mode = text(v, 'mode');
      if (mode === 'off') {
        return { operations: [{ op: 'unset', path: 'align' }], errors, skip: (stream) => (stream.align ? undefined : 'alignment is off already') };
      }
      const ops: BulkOp[] = [];
      if (mode === 'on') {
        const picking = text(v, 'with') === 'pick';
        const servers = picking ? list(v, 'servers') : [];
        if (picking && servers.length === 0) errors.push('Servers and groups: pick at least one, or align with all servers');
        // All servers: the key is left out (as the stream form does), and a list the stream had is dropped.
        ops.push(picking ? { op: 'set', path: 'align.with', value: servers } : { op: 'unset', path: 'align.with' });
      }
      const min = whole(v, 'min_s', 'Shortest delay', errors, 1, 60);
      const max = whole(v, 'max_s', 'Longest delay', errors, 2, 120);
      if (min !== undefined && max !== undefined && max <= min) errors.push('Longest delay: it must be more than the shortest delay');
      if (min !== undefined) ops.push({ op: 'set', path: 'align.min_s', value: min });
      if (max !== undefined) ops.push({ op: 'set', path: 'align.max_s', value: max });
      if (mode === 'change' && ops.length === 0) errors.push('Give a shortest or a longest delay to change');
      // Without a list, only a delay makes the section exist on a stream that has none.
      if (mode === 'on' && min === undefined && max === undefined && text(v, 'with') !== 'pick') errors.push('Give a shortest or a longest delay, or pick the servers to align with');
      return { operations: ops, errors, ...(mode === 'change' ? { skip: (stream: Obj) => (stream.align ? undefined : 'it does not align') } : {}) };
    },
  },
  {
    key: 'enable',
    group: 'State',
    label: 'Turn streams on',
    title: 'Turn streams on',
    hint: 'The streams start (or wait for a viewer, when they are on demand).',
    fields: [],
    build: () => ({ action: { action: 'enable' }, errors: [] }),
  },
  {
    key: 'disable',
    group: 'State',
    label: 'Turn streams off',
    title: 'Turn streams off',
    hint: 'The streams stop. Their settings stay.',
    fields: [],
    build: () => ({ action: { action: 'disable' }, errors: [] }),
  },
];

export const RECIPES: RecipeDef[] = RECIPES_LIST;

export const recipeOf = (key: string): RecipeDef | undefined => RECIPES.find((r) => r.key === key);

/** The answers a form starts with. */
export function initialValues(def: RecipeDef): RecipeValues {
  return Object.fromEntries(def.fields.map((f) => [f.key, f.kind === 'softcams' || f.kind === 'tags' || f.kind === 'servers' ? [] : (f.initial ?? '')]));
}

/**
 * What a recipe does to a selection: the streams it leaves out (with the reason) and the ones it
 * changes, in the order of `ids`.
 */
export function splitStreams(config: unknown, ids: string[], result: RecipeResult): { keep: string[]; skipped: { id: string; reason: string }[] } {
  const streams = ((config as { streams?: Obj[] } | null)?.streams ?? []) as Obj[];
  const keep: string[] = [];
  const skipped: { id: string; reason: string }[] = [];
  for (const id of ids) {
    const stream = streams.find((s) => s.id === id);
    const reason = stream && result.skip ? result.skip(stream) : undefined;
    if (reason) skipped.push({ id, reason });
    else keep.push(id);
  }
  return { keep, skipped };
}
