// A small reader for the config JSON Schema (GET /config/schema, generated from the Rust types).
// It serves two jobs: telling the form editor which control a node needs, and a quick client-side
// check of a draft. The server stays the judge; its errors (422) are shown on top of these.
//
// Only the constructs schemars emits for the config are handled: $ref, nullable types, enums
// written as `oneOf` of constants, tagged unions (`oneOf` of objects with a `type` constant),
// `anyOf`, maps and lists.

import { api } from './api';
import { plain } from './plainhint';

export interface Node {
  $ref?: string;
  type?: string | string[];
  properties?: Record<string, Node>;
  required?: string[];
  additionalProperties?: boolean | Node;
  items?: Node;
  enum?: unknown[];
  const?: unknown;
  oneOf?: Node[];
  anyOf?: Node[];
  description?: string;
  default?: unknown;
  minimum?: number;
  maximum?: number;
  minItems?: number;
  pattern?: string;
  format?: string;
  examples?: unknown[];
  /**
   * The setting means something only next to some values of a sibling (`{"type": ["eit"]}`: only
   * for sources of type `eit`; `{"url": ["*"]}`: only when `url` is set). Generated from the
   * config types; "Pin defaults" leaves such a setting out where it does not apply.
   */
  'x-applies-when'?: Record<string, string[]>;
  /**
   * Left out, it follows another layer (a profile, `settings.quality`, `settings.failover`,
   * `epg.defaults`, the audio of the transcoder), so its default is not what it means: nothing in it
   * or below it is pinned. Generated from the config types.
   */
  'x-inherits'?: boolean;
  $defs?: Record<string, Node>;
}

export type Kind =
  | 'string'
  | 'secret'
  | 'integer'
  | 'number'
  | 'boolean'
  | 'enum'
  | 'pid'
  | 'rtp'
  | 'unicable_position'
  | 'hls_variant'
  | 'subtitles'
  | 'ts_subtitles'
  | 'two_factor'
  | 'fallback'
  | 'object'
  | 'map'
  | 'array'
  | 'union'
  | 'any';

export interface EnumOption {
  value: string;
  description?: string;
}

/** What a node means to a form: its kind, whether null is allowed and the resolved node. */
export interface Shape {
  kind: Kind;
  /** The node with `$ref` followed (annotations of the referring node win). */
  node: Node;
  /** Name of the `$defs` entry the node came from, when it was a reference. */
  ref?: string;
  nullable: boolean;
  options?: EnumOption[];
  /** For unions: the variants by tag. */
  variants?: { tag: string; node: Node; description?: string }[];
  /** For unions: the key that holds the tag (`type`, or `system` for a tuning). */
  tagKey?: string;
  /** For arrays: the item node. */
  item?: Node;
}

/** Keys a tagged union can use to name its variant. */
const TAG_KEYS = ['type', 'system'];

export class SchemaModel {
  readonly root: Node;
  private readonly defs: Record<string, Node>;

  constructor(root: Node) {
    this.root = root;
    this.defs = root.$defs ?? {};
  }

  /** Follows `$ref`, merging the annotations written next to it (`default`, `description`). */
  resolve(node: Node): { node: Node; ref?: string } {
    if (!node.$ref) return { node };
    const name = node.$ref.replace('#/$defs/', '');
    const target = this.defs[name];
    if (!target) return { node };
    const { $ref: _ref, ...own } = node;
    const merged = { ...target, ...own };
    return { node: merged, ref: name };
  }

  def(name: string): Node | undefined {
    return this.defs[name];
  }

  /** The kind of control a node needs. */
  shape(input: Node): Shape {
    let { node, ref } = this.resolve(input);
    let nullable = false;

    // `anyOf: [X, null]` (an optional reference) and `type: [T, null]` (an optional scalar).
    if (node.anyOf) {
      const rest = node.anyOf.filter((n) => n.type !== 'null');
      if (rest.length !== node.anyOf.length && rest.length === 1) {
        nullable = true;
        const inner = this.resolve(rest[0]);
        node = { ...inner.node, description: node.description ?? inner.node.description, default: node.default ?? inner.node.default };
        ref = inner.ref;
      }
    }
    if (Array.isArray(node.type)) {
      const rest = node.type.filter((t) => t !== 'null');
      nullable = nullable || rest.length !== node.type.length;
      node = { ...node, type: rest.length === 1 ? rest[0] : rest };
    }

    if (ref === 'Secret') return { kind: 'secret', node, ref, nullable };
    if (ref === 'PidSelector') return { kind: 'pid', node, ref, nullable };
    if (ref === 'RtpMode') return { kind: 'rtp', node, ref, nullable };
    if (ref === 'UnicablePosition') return { kind: 'unicable_position', node, ref, nullable };
    if (ref === 'HlsVariant') return { kind: 'hls_variant', node, ref, nullable };
    if (ref === 'Subtitles') return { kind: 'subtitles', node, ref, nullable };
    if (ref === 'TsSubtitles') return { kind: 'ts_subtitles', node, ref, nullable };
    if (ref === 'Require2fa') return { kind: 'two_factor', node, ref, nullable };
    if (ref === 'Fallback') return { kind: 'fallback', node, ref, nullable };

    if (node.enum) {
      return { kind: 'enum', node, ref, nullable, options: node.enum.map((v) => ({ value: String(v) })) };
    }
    if (node.oneOf) {
      const consts = node.oneOf.filter((n) => n.const !== undefined);
      if (consts.length === node.oneOf.length) {
        return {
          kind: 'enum',
          node,
          ref,
          nullable,
          options: consts.map((n) => ({ value: String(n.const), description: n.description })),
        };
      }
      const tagged = node.oneOf.map((n) => this.resolve(n).node);
      const tagKey = TAG_KEYS.find((k) => tagged.every((n) => n.properties?.[k]?.const !== undefined));
      if (tagKey) {
        return {
          kind: 'union',
          node,
          ref,
          nullable,
          tagKey,
          variants: tagged.map((n) => ({
            tag: String(n.properties?.[tagKey]?.const),
            node: n,
            description: n.description,
          })),
        };
      }
    }
    if (node.anyOf) return { kind: 'any', node, ref, nullable };

    switch (node.type) {
      case 'string':
        return { kind: 'string', node, ref, nullable };
      case 'integer':
        return { kind: 'integer', node, ref, nullable };
      case 'number':
        return { kind: 'number', node, ref, nullable };
      case 'boolean':
        return { kind: 'boolean', node, ref, nullable };
      case 'array':
        return { kind: 'array', node, ref, nullable, item: node.items ?? {} };
      case 'object':
        if (node.properties) return { kind: 'object', node, ref, nullable };
        if (node.additionalProperties && typeof node.additionalProperties === 'object') {
          return { kind: 'map', node, ref, nullable, item: node.additionalProperties };
        }
        return { kind: 'any', node, ref, nullable };
      default:
        return { kind: 'any', node, ref, nullable };
    }
  }

  /** The schema of the variant of a tagged union with this tag. */
  variant(unionNode: Node, tag: string): Node | undefined {
    return this.shape(unionNode).variants?.find((v) => v.tag === tag)?.node;
  }

  /** The value the server assumes when a key is absent, when the schema says so. */
  defaultOf(node: Node): unknown {
    return this.resolve(node).node.default;
  }
}

let cached: Promise<SchemaModel> | null = null;

/** Loads the config schema once per page load. */
export function loadSchema(): Promise<SchemaModel> {
  if (!cached) {
    cached = api.get<Node>('/config/schema').then((root) => new SchemaModel(root));
    cached.catch(() => (cached = null));
  }
  return cached;
}

// ---------------------------------------------------------------------------------------
// Paths

/** `["streams", 2, "outputs", 0, "port"]` from `streams[2].outputs[0].port`. */
export function parsePath(path: string): (string | number)[] {
  const out: (string | number)[] = [];
  for (const part of path.split('.')) {
    if (part === '') continue;
    const match = /^([^[\]]*)((?:\[\d+\])*)$/.exec(part);
    if (!match) {
      out.push(part);
      continue;
    }
    if (match[1] !== '') out.push(match[1]);
    for (const idx of match[2].matchAll(/\[(\d+)\]/g)) out.push(Number(idx[1]));
  }
  return out;
}

/** `streams[2].outputs[0].port` from `["streams", 2, "outputs", 0, "port"]`. */
export function formatPath(segments: (string | number)[]): string {
  let out = '';
  for (const s of segments) {
    if (typeof s === 'number') out += `[${s}]`;
    else out += out === '' ? s : `.${s}`;
  }
  return out;
}

/** Drops the `streams[n].` prefix server paths of a stream route carry. */
export function streamRelative(path: string): string {
  return path.replace(/^streams\[\d+\]\.?/, '');
}

/** Drops the `adapters[n].` prefix server paths of an adapter route carry. */
export function adapterRelative(path: string): string {
  return path.replace(/^adapters\[\d+\]\.?/, '');
}

// ---------------------------------------------------------------------------------------
// Client-side check

export interface Issue {
  path: string;
  message: string;
}

function typeName(v: unknown): string {
  if (v === null) return 'null';
  if (Array.isArray(v)) return 'array';
  return typeof v;
}

/** Checks `value` against `node`; returns the problems with their paths. */
export function validate(model: SchemaModel, node: Node, value: unknown, base: (string | number)[] = []): Issue[] {
  const out: Issue[] = [];
  walk(model, node, value, base, out);
  return out;
}

function walk(model: SchemaModel, input: Node, value: unknown, at: (string | number)[], out: Issue[]) {
  const add = (message: string) => out.push({ path: formatPath(at), message });
  const shape = model.shape(input);
  if (value === null || value === undefined) {
    if (value === null && !shape.nullable && shape.kind !== 'any') add('This value cannot be empty.');
    return;
  }
  const node = shape.node;
  switch (shape.kind) {
    case 'string':
    case 'secret': {
      if (typeof value !== 'string') return add('Expected text.');
      if (node.pattern && value !== '***' && !new RegExp(node.pattern).test(value)) {
        add(node.description?.split('\n')[0] ? `Not valid. ${plain(node.description.split('\n')[0])}` : 'The format is not valid.');
      }
      return;
    }
    case 'integer':
    case 'number': {
      if (typeof value !== 'number' || Number.isNaN(value)) return add('Expected a number.');
      if (shape.kind === 'integer' && !Number.isInteger(value)) return add('Expected a whole number.');
      if (node.minimum !== undefined && value < node.minimum) add(`Must be at least ${node.minimum}.`);
      if (node.maximum !== undefined && value > node.maximum) add(`Must be at most ${node.maximum}.`);
      return;
    }
    case 'boolean':
      if (typeof value !== 'boolean') add('Expected true or false.');
      return;
    case 'enum':
      if (!shape.options?.some((o) => o.value === String(value))) {
        add(`Must be one of: ${shape.options?.map((o) => o.value).join(', ')}.`);
      }
      return;
    case 'pid': {
      if (typeof value === 'number') {
        if (!Number.isInteger(value) || value < 0 || value > 8190) add('A PID is a number from 0 to 8190.');
      } else if (typeof value === 'string') {
        const pattern = model.def('PidSelector')?.anyOf?.find((n) => n.pattern)?.pattern;
        if (pattern && !new RegExp(pattern).test(value)) {
          add('Use a PID number or a selector such as video, audio, audio:eng or codec:h264.');
        }
      } else add('Expected a PID number or a selector.');
      return;
    }
    case 'rtp':
      if (typeof value !== 'boolean' && value !== 'auto') add('Must be auto, true or false.');
      return;
    case 'unicable_position':
      if (value !== 'a' && value !== 'b' && !(Number.isInteger(value) && (value as number) >= 1 && (value as number) <= 64)) {
        add('Pick A, B or a position from 1 to 64.');
      }
      return;
    case 'two_factor':
      if (value !== false && value !== 'admins' && value !== 'all') add('Pick off, administrators or everyone.');
      return;
    case 'fallback': {
      if (value === 'none') return;
      const o = value as Record<string, Record<string, unknown> | string>;
      if (typeof value !== 'object' || Object.keys(o).length !== 1) return add('Pick none, a picture, a video or a stream.');
      const image = o.image as Record<string, unknown> | undefined;
      const file = o.file as Record<string, unknown> | undefined;
      if (image && !image.path && !image.url) add('Pick a picture.');
      if (file && !file.path) add('Pick a video.');
      if ('stream' in o && !o.stream) add('Pick a stream.');
      return;
    }
    case 'hls_variant':
      if (value !== 'highest' && value !== 'lowest' && typeof value !== 'object') add('Pick highest, lowest or a limit.');
      return;
    case 'array': {
      if (!Array.isArray(value)) return add('Expected a list.');
      if (node.minItems !== undefined && value.length < node.minItems) {
        add(node.minItems === 1 ? 'Add at least one.' : `Add at least ${node.minItems}.`);
      }
      value.forEach((v, i) => walk(model, shape.item ?? {}, v, [...at, i], out));
      return;
    }
    case 'map': {
      if (typeof value !== 'object' || Array.isArray(value)) return add('Expected an object.');
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
        walk(model, shape.item ?? {}, v, [...at, k], out);
      }
      return;
    }
    case 'object': {
      if (typeof value !== 'object' || Array.isArray(value)) return add(`Expected an object, found ${typeName(value)}.`);
      const obj = value as Record<string, unknown>;
      const props = node.properties ?? {};
      for (const key of node.required ?? []) {
        if (obj[key] === undefined || obj[key] === null) {
          out.push({ path: formatPath([...at, key]), message: 'This field is required.' });
        }
      }
      for (const [k, v] of Object.entries(obj)) {
        if (props[k]) walk(model, props[k], v, [...at, k], out);
        else if (node.additionalProperties === false) {
          out.push({ path: formatPath([...at, k]), message: `Unknown setting "${k}".` });
        }
      }
      return;
    }
    case 'union': {
      if (typeof value !== 'object' || value === null || Array.isArray(value)) return add('Expected an object.');
      const key = shape.tagKey ?? 'type';
      const tag = (value as Record<string, unknown>)[key];
      const variant = shape.variants?.find((v) => v.tag === tag);
      if (!variant) {
        const tags = shape.variants?.map((v) => v.tag).join(', ');
        out.push({ path: formatPath([...at, key]), message: `Pick a type: ${tags}.` });
        return;
      }
      walk(model, variant.node, value, at, out);
      return;
    }
    default:
      return;
  }
}

/** An object without keys. */
export function isPlainEmpty(v: unknown): boolean {
  return v !== null && typeof v === 'object' && !Array.isArray(v) && Object.keys(v as object).length === 0;
}

/** Removes what an absent key already says: nulls, empty text, empty lists and objects. */
export function prune(model: SchemaModel, node: Node, value: unknown): unknown {
  const shape = model.shape(node);
  if (value === null || value === undefined) return undefined;
  switch (shape.kind) {
    case 'string':
      return value === '' ? undefined : value;
    case 'secret':
      return value === '' ? undefined : value;
    case 'array': {
      if (!Array.isArray(value)) return value;
      const items = value
        .map((v) => prune(model, shape.item ?? {}, v))
        .filter((v) => v !== undefined);
      return items.length === 0 ? undefined : items;
    }
    case 'map': {
      if (typeof value !== 'object') return value;
      const entries = Object.entries(value as Record<string, unknown>)
        .filter(([k]) => k.trim() !== '')
        .map(([k, v]) => [k, prune(model, shape.item ?? {}, v)] as const)
        .filter(([, v]) => v !== undefined);
      return entries.length === 0 ? undefined : Object.fromEntries(entries);
    }
    case 'object': {
      if (typeof value !== 'object' || Array.isArray(value)) return value;
      const props = shape.node.properties ?? {};
      const required = shape.node.required ?? [];
      const out: Record<string, unknown> = {};
      for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
        const p = props[k] ? prune(model, props[k], v) : v;
        if (p === undefined) continue;
        // A section the form opened without anything in it (`cluster: {}`, which the form makes
        // so it has an object to bind into) says the same as an absent one, unless the parent
        // requires it. Without this, merely viewing a section would look like an edit.
        if (isPlainEmpty(p) && !required.includes(k)) continue;
        out[k] = p;
      }
      // An empty optional object means the same as an absent one; a required one stays.
      return Object.keys(out).length === 0 && shape.node.required === undefined ? undefined : out;
    }
    case 'union': {
      if (typeof value !== 'object' || value === null) return value;
      const tag = (value as Record<string, unknown>)[shape.tagKey ?? 'type'];
      const variant = shape.variants?.find((v) => v.tag === tag)?.node;
      return variant ? prune(model, variant, value) : value;
    }
    default:
      return value;
  }
}

/** A readable label for a config key: `socket_buffer_kb` becomes "Socket buffer (KiB)". */
export function labelOf(key: string): string {
  const units: [RegExp, string][] = [
    [/_kbps$/, ' (kbit/s)'],
    [/_kb$/, ' (KiB)'],
    [/_ms$/, ' (ms)'],
    [/_us$/, ' (µs)'],
    [/_mhz$/, ' (MHz)'],
    [/_s$/, ' (s)'],
    [/_db$/, ' (dB)'],
    [/_lufs$/, ' (LUFS)'],
    [/_lu$/, ' (LU)'],
  ];
  let unit = '';
  let base = key;
  for (const [re, text] of units) {
    if (re.test(base)) {
      base = base.replace(re, '');
      unit = text;
      break;
    }
  }
  const acronyms: Record<string, string> = {
    pnr: 'PNR',
    tsid: 'TSID',
    onid: 'ONID',
    pid: 'PID',
    pids: 'PIDs',
    psi: 'PSI',
    pat: 'PAT',
    pmt: 'PMT',
    sdt: 'SDT',
    nit: 'NIT',
    cat: 'CAT',
    eit: 'EIT',
    tdt: 'TDT',
    id: 'ID',
    ttl: 'TTL',
    tls: 'TLS',
    url: 'URL',
    epg: 'EPG',
    rtp: 'RTP',
    srt: 'SRT',
    xmltv: 'XMLTV',
    igmp: 'IGMP',
    cbr: 'CBR',
    lcn: 'LCN',
    fec: 'FEC',
    khz: 'kHz',
    mhz: 'MHz',
    dvb: 'DVB',
    ip: 'IP',
    ca: 'CA',
    cas: 'CA',
    ci: 'CI',
    ts: 'TS',
    api: 'API',
    pbkeylen: 'Key length',
    streamid: 'Stream ID',
  };
  const words = base.split('_').map((w, i) => acronyms[w] ?? (i === 0 ? w.charAt(0).toUpperCase() + w.slice(1) : w));
  return words.join(' ') + unit;
}

/** The first sentence of a description: short enough for a hint under a field. */
export function hintOf(description: string | undefined): string {
  if (!description) return '';
  const flat = description.replace(/`/g, '').replace(/\s*\n\s*/g, ' ').trim();
  const end = flat.search(/[.!?](\s|$)/);
  return plain(end >= 0 && end < 200 ? flat.slice(0, end + 1) : flat.slice(0, 200));
}

/**
 * Rows of a list of secrets that are still empty (stored tokens that need typing again after a
 * removal). `prune` drops empty rows, so they have to be found in the form's own data.
 */
export function emptySecretRows(model: SchemaModel, node: Node, value: unknown, at: (string | number)[] = []): Issue[] {
  const out: Issue[] = [];
  const visit = (n: Node, v: unknown, here: (string | number)[]) => {
    if (v === null || v === undefined) return;
    const shape = model.shape(n);
    if (shape.kind === 'array' && Array.isArray(v)) {
      const itemKind = model.shape(shape.item ?? {}).kind;
      v.forEach((x, i) => {
        if (itemKind === 'secret' && x === '') {
          out.push({ path: formatPath([...here, i]), message: 'Type this value again or remove the row.' });
        } else visit(shape.item ?? {}, x, [...here, i]);
      });
    } else if (shape.kind === 'object' && typeof v === 'object') {
      for (const [k, p] of Object.entries(shape.node.properties ?? {})) visit(p, (v as Record<string, unknown>)[k], [...here, k]);
    } else if (shape.kind === 'union' && typeof v === 'object') {
      const tag = (v as Record<string, unknown>)[shape.tagKey ?? 'type'];
      const variant = shape.variants?.find((x) => x.tag === tag)?.node;
      if (variant) visit(variant, v, here);
    }
  };
  visit(node, value, at);
  return out;
}
