// Defaults in the forms (task 18.7): what an empty optional setting means, shown as a hint and a
// placeholder; the defaults a new entry starts with; and "Pin defaults", which writes today's
// defaults into the settings that are left empty, so an update that changes a default cannot
// change what a running config does.
//
// The defaults are the `default` of the config JSON schema (schema/gammity.schema.json). This file
// only imports types: the unit tests load it on its own, with a small model of their own.

import type { Node, Shape } from './schema';

/** The part of `SchemaModel` that this file needs. */
export interface ShapeSource {
  shape(node: Node): Shape;
  variant(unionNode: Node, tag: string): Node | undefined;
}

type Obj = Record<string, unknown>;

/** The kinds of setting whose default is one value that can be written as it is. */
const SCALAR: ReadonlySet<string> = new Set(['string', 'integer', 'number', 'boolean', 'enum']);

/** Settings that are never pinned or prefilled: identity and switches, not tunables. */
const SKIP_KEYS: ReadonlySet<string> = new Set(['id', 'type', 'enabled', 'system', '$schema', 'version']);

/**
 * Settings whose default only holds together with another setting: `cbr_buffer_ms` means nothing
 * without `cbr_kbps`. Pinned only when the other one is set.
 */
const NEEDS: Readonly<Record<string, string>> = { cbr_buffer_ms: 'cbr_kbps' };

/** Settings that exclude each other (the server refuses both): pinned only when the other is empty. */
const EXCLUDES: Readonly<Record<string, string>> = { gop_s: 'gop_frames', gop_frames: 'gop_s' };

/** Units of a setting by the end of its name. */
const UNITS: readonly (readonly [RegExp, string])[] = [
  [/_ms$/, 'ms'],
  [/_us$/, 'us'],
  [/_s$/, 's'],
  [/_kbps$/, 'kbit/s'],
  [/_mbps$/, 'Mbit/s'],
  [/_bps$/, 'bit/s'],
  [/_kbd$/, 'kBd'],
  [/_mhz$/, 'MHz'],
  [/_hz$/, 'Hz'],
  [/_mb$/, 'MB'],
  [/_gb$/, 'GB'],
  [/_kb$/, 'KiB'],
  [/_db$/, 'dB'],
  [/_dbtp$/, 'dBTP'],
  [/_lufs$/, 'LUFS'],
  [/_lu$/, 'LU'],
  [/_percent$/, '%'],
  [/(^|_)days$/, 'days'],
  [/_h$/, 'h'],
];

/** The unit of a setting, from the end of its name (`timeout_s` is seconds), when it has one. */
export function unitOf(key: string): string | undefined {
  return UNITS.find(([re]) => re.test(key))?.[1];
}

/** No value: absent, null or an empty text. An empty list is a value (it was set on purpose). */
const unset = (v: unknown): boolean => v === undefined || v === null || v === '';
const isEmpty = (v: unknown): boolean => unset(v) || (Array.isArray(v) && v.length === 0);

/** A default as the hint writes it: `7 days`, `5 s`, `on`, `utf8`. */
export function formatDefault(key: string, value: unknown): string {
  if (typeof value === 'boolean') return value ? 'on' : 'off';
  if (Array.isArray(value)) return value.map(String).join(', ');
  if (typeof value === 'number') {
    const unit = unitOf(key);
    if (!unit) return String(value);
    return `${value} ${unit === 'days' && value === 1 ? 'day' : unit}`;
  }
  return String(value);
}

/**
 * The hint of a setting that has a default: `Default: 7 days`. Nothing when the setting has no
 * default, is not a single value, or already holds the default.
 */
export function defaultHint(shape: Shape, key: string, value: unknown): string | undefined {
  if (!SCALAR.has(shape.kind) && !(shape.kind === 'array' && Array.isArray(shape.node.default))) return undefined;
  const def = shape.node.default;
  if (def === undefined || def === null || (Array.isArray(def) && def.length === 0)) return undefined;
  if (!isEmpty(value) && JSON.stringify(value) === JSON.stringify(def)) return undefined;
  return `Default: ${formatDefault(key, def)}`;
}

/** The default of a setting when it is one that can be written (a single value or a list of values). */
function writable(model: ShapeSource, node: Node, key: string): unknown {
  if (SKIP_KEYS.has(key)) return undefined;
  const shape = model.shape(node);
  const def = shape.node.default;
  if (def === undefined || def === null) return undefined;
  if (SCALAR.has(shape.kind)) return typeof def === 'object' ? undefined : def;
  if (shape.kind === 'array' && Array.isArray(def) && def.length > 0 && def.every((x) => typeof x !== 'object')) return def;
  return undefined;
}

/**
 * Whether a setting applies to the object it is in (`x-applies-when` in the schema): an EPG source
 * of type `xmltv` takes no `schedule`, an input without `url` no `publisher`. The discriminator
 * that is not written counts as its default (`type` of an EPG source is `xmltv`).
 */
export function appliesTo(model: ShapeSource, node: Node, props: Record<string, Node>, obj: Obj): boolean {
  // What is left out follows something else: a profile that supplies the settings an entry does not
  // set, or `epg.defaults` for the EPG settings of a stream. Writing the default would override that.
  if (node['x-inherits'] || !unset(obj.profile)) return false;
  const when = node['x-applies-when'];
  if (!when) return true;
  return Object.entries(when).every(([tagKey, values]) => {
    const written = obj[tagKey];
    if (values.includes('*')) return !unset(written);
    const current = unset(written) ? model.shape(props[tagKey] ?? {}).node.default : written;
    return values.includes(String(current));
  });
}

/** Whether the default of `key` may be written next to the settings already in `obj`. */
function allowed(key: string, obj: Obj): boolean {
  const need = NEEDS[key];
  if (need && unset(obj[need])) return false;
  const excl = EXCLUDES[key];
  if (excl && !unset(obj[excl])) return false;
  return true;
}

/** The keys of an object node as the form draws them first: the layout's primary list, else all. */
function shownKeys(props: Record<string, Node>, layout: string, layouts: Record<string, string[]>): string[] {
  const all = Object.keys(props).filter((k) => !SKIP_KEYS.has(k));
  const primary = layouts[layout];
  return primary ? primary.filter((k) => all.includes(k)) : all;
}

/**
 * What a new entry starts with: the default of every setting its form shows first (the layout's
 * primary settings, or all of them when the form has no such split), written into `item` where
 * the setting is empty. Settings that need another setting stay out. Returns `item`.
 *
 * - `variantNode`: the schema of the entry (the variant, for a tagged union).
 * - `layout`: the key of the form layout (`Output:hls`, `Softcam`), when it has one.
 */
export function prefillDefaults(
  model: ShapeSource,
  variantNode: Node | undefined,
  layout: string,
  layouts: Record<string, string[]>,
  item: Obj,
): Obj {
  const props = variantNode ? model.shape(variantNode).node.properties : undefined;
  if (!props) return item;
  for (const key of shownKeys(props, layout, layouts)) {
    if (!unset(item[key])) continue;
    const def = writable(model, props[key], key);
    if (def !== undefined && allowed(key, item) && appliesTo(model, props[key], props, item)) item[key] = structuredClone(def);
  }
  return item;
}

/** One setting that pinning filled. */
export interface Pinned {
  /** Dotted path with list positions: `streams[0].inputs[0].timeout_s`. */
  path: string;
  /** The top-level section of the config it is in (`streams`). */
  section: string;
  value: unknown;
}

const join = (path: string, key: string) => (path === '' ? key : `${path}.${key}`);

/**
 * Writes the default into every setting under `value` that is empty and has one, going through
 * objects, tagged unions, lists and maps that are present. A section that is absent is not
 * created, except the sections the caller lists in `create` (the top-level objects of the config,
 * whose settings have defaults even when the section is not in the file). Mutates `value` and
 * returns what it filled.
 */
export function pinDefaults(model: ShapeSource, node: Node, value: unknown, create: readonly string[] = []): Pinned[] {
  const out: Pinned[] = [];
  // `single`: the object is one of the file's own sections, not (a part of) an entry of a list or
  // a map. Only a walk that starts at the config (it names the top-level `create` sections) creates
  // the sections inside them; pinning one stream leaves the sections of that stream as they are.
  const walk = (n: Node, v: unknown, path: string, section: string, single = create.length > 0) => {
    const shape = model.shape(n);
    if (shape.kind === 'array') {
      if (!Array.isArray(v) || !shape.item) return;
      v.forEach((x, i) => walk(shape.item as Node, x, `${path}[${i}]`, section, false));
      return;
    }
    if (shape.kind === 'map') {
      if (v === null || typeof v !== 'object' || !shape.item) return;
      for (const [k, x] of Object.entries(v as Obj)) walk(shape.item, x, `${path}.${k}`, section, false);
      return;
    }
    if (shape.kind !== 'object' && shape.kind !== 'union') return;
    if (v === null || typeof v !== 'object' || Array.isArray(v)) return;
    const obj = v as Obj;
    let props: Record<string, Node> | undefined;
    if (shape.kind === 'union') {
      const tag = obj[shape.tagKey ?? 'type'];
      props = shape.variants?.find((x) => x.tag === tag)?.node.properties;
    } else props = shape.node.properties;
    if (!props) return;
    for (const [key, child] of Object.entries(props)) {
      // What is left out follows another layer (a profile, `settings.quality`, `epg.defaults`):
      // nothing in it or below it is pinned (`x-inherits` in the schema).
      if (SKIP_KEYS.has(key) || child['x-inherits']) continue;
      const at = join(path, key);
      const here = section === '' ? key : section;
      const cur = obj[key];
      if (unset(cur)) {
        const def = writable(model, child, key);
        if (def !== undefined && allowed(key, obj) && appliesTo(model, child, props, obj)) {
          obj[key] = structuredClone(def);
          out.push({ path: at, section: here, value: def });
          continue;
        }
        // A section that is always there, as the schema says by its `default: {}`, even when the
        // file leaves it out (`settings.update`): start it empty and fill what it has. At the top
        // the caller lists them; the sections of an entry of a list stay as the entry has them.
        const childShape = model.shape(child);
        const always =
          childShape.kind === 'object' &&
          (path === '' ? create.includes(key) : single && !childShape.nullable && typeof childShape.node.default === 'object' && childShape.node.default !== null);
        if (always) {
          const made: Obj = {};
          walk(child, made, at, here, single);
          if (Object.keys(made).length > 0) obj[key] = made;
        }
        continue;
      }
      walk(child, cur, at, here, single);
    }
  };
  walk(node, value, '', '');
  return out;
}

/** The count of pinned settings per section, in the order the sections first appear. */
export function pinCounts(pinned: readonly Pinned[]): { section: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const p of pinned) counts.set(p.section, (counts.get(p.section) ?? 0) + 1);
  return [...counts].map(([section, count]) => ({ section, count }));
}
