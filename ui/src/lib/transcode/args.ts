// Checks the editors of the transcoding pages run while typing: the private encoder options and
// the custom ffmpeg arguments of a video or audio stream. The custom arguments are read with the
// allow-list of the server (extra-args.json, generated from crates/gammity-config/src/
// extra_args.rs; a Rust test keeps it in step): every option has a fixed arity and a value rule.
// The server stays the judge; these only give the message at the field before the change is
// saved.

import table from './extra-args.json' with { type: 'json' };

/** Most arguments in one list. */
export const EXTRA_ARGS_MAX: number = table.max_items;
/** Longest argument, in bytes. */
export const EXTRA_ARG_MAX_BYTES: number = table.max_bytes;

/** The rule for the name of an encoder option, in words (shown as help text). */
export const ENCODER_KEY_HELP = 'Names use lowercase letters, digits, _ and -, up to 32 characters.';
/** The rule for the value of an encoder option, in words (shown as help text). */
export const ENCODER_VALUE_HELP = 'Values are 1 to 64 characters from A-Z a-z 0-9 _ . : + , -';

// ---- the allow-list -------------------------------------------------------------------------

export type Track = 'video' | 'audio';
export type Family = string;

/** How a value is checked (see `Rule` on the server). */
export type Rule =
  | { kind: 'int'; min: number; max: number }
  | { kind: 'real'; min: number; max: number }
  | { kind: 'bool' }
  | { kind: 'bitrate' }
  | { kind: 'enum'; values: string[] }
  | { kind: 'pair'; min: number; max: number }
  | { kind: 'flags'; add: string[]; remove: string[] }
  | { kind: 'params'; list: string };

/** One option the server accepts. */
export interface OptionSpec {
  name: string;
  track: Track;
  /** Encoder families; empty: every encoder of the track. */
  families: Family[];
  /** The value it takes; null: none. */
  value: Rule | null;
  help: string;
}

interface ParamListSpec {
  id: string;
  option: string;
  keys: { name: string; rule: Rule }[];
  owned: { name: string; reason: string }[];
}

export const OPTIONS = table.options as OptionSpec[];
const REFUSED = new Map(table.refused.map((r) => [r.name, r.reason]));
const PARAM_LISTS = new Map((table.param_lists as ParamListSpec[]).map((l) => [l.id, l]));
const LABELS = new Map(table.families.map((f) => [f.id, f.label]));
const FAMILY_TRACK = new Map(table.families.map((f) => [f.id, f.track as Track]));

/** The display name of a family. */
export const familyLabel = (f: Family): string => LABELS.get(f) ?? f;

/** The encoder families a video codec can end up with: the CPU encoders (AV1: libsvtav1, and
 *  libaom-av1 when the build has no libsvtav1) and the GPU families. */
export function videoFamilies(codec: string | undefined): Family[] {
  switch (codec ?? 'h264') {
    case 'h264':
      return ['x264', 'nvenc', 'qsv', 'vaapi', 'amf'];
    case 'hevc':
      return ['x265', 'nvenc', 'qsv', 'vaapi', 'amf'];
    case 'av1':
      return ['svtav1', 'aom', 'nvenc', 'qsv', 'vaapi', 'amf'];
    case 'mpeg2':
      return ['mpeg2'];
    default:
      return [];
  }
}

/** The encoder family of an audio codec; every audio family when the codec is inherited. */
export function audioFamilies(codec: string | undefined): Family[] {
  switch (codec) {
    case undefined:
    case null:
      return table.families.filter((f) => f.track === 'audio').map((f) => f.id);
    case 'copy':
      return [];
    case 'aac':
      return ['aac'];
    case 'opus':
      return ['opus'];
    case 'ac3':
    case 'eac3':
      return ['ac3'];
    case 'mp2':
      return ['mp2'];
    default:
      return ['g711'];
  }
}

const specsNamed = (track: Track, name: string) => OPTIONS.filter((s) => s.track === track && s.name === name);
const applies = (s: OptionSpec, f: Family) => FAMILY_TRACK.get(f) === s.track && (s.families.length === 0 || s.families.includes(f));

/** Whether `s` is a plain decimal number: an optional `-`, digits, an optional fraction. */
export const isNumber = (s: string): boolean => /^-?[0-9]+(\.[0-9]+)?$/.test(s);

/** The arity of an option name for a track: 0 or 1, or null when the server does not know it. */
export function arity(track: Track, name: string): number | null {
  const specs = specsNamed(track, name.replace(/^-/, ''));
  if (specs.length === 0) return null;
  return specs[0].value === null ? 0 : 1;
}

function takesDash(rule: Rule, value: string): boolean {
  if (rule.kind === 'int' || rule.kind === 'real' || rule.kind === 'pair') return /^-[0-9]/.test(value);
  return rule.kind === 'flags';
}

function unsafeValue(value: string, rule: Rule): string | null {
  if (value.includes('/') || value.includes('\\')) return 'names a path or an address';
  if (value.startsWith('.') || value.startsWith('@')) return 'starts with `.` or `@`, which can name a file';
  if (rule.kind !== 'params' && /^[A-Za-z][A-Za-z0-9+.,-]*:/.test(value)) return 'starts like a protocol (`name:`)';
  return null;
}

const inRange = (n: number, min: number, max: number) => n >= min && n <= max;
const quote = (s: string) => JSON.stringify(s);

/** The clause that follows "the value of -x" when `value` breaks `rule`; null when it is fine. */
function check(rule: Rule, value: string, inParams: boolean): string | null {
  const fail = (what: string) => `must be ${what}`;
  switch (rule.kind) {
    case 'int':
      return isNumber(value) && !value.includes('.') && inRange(Number(value), rule.min, rule.max) ? null : fail(`a whole number from ${rule.min} to ${rule.max}`);
    case 'real':
      return isNumber(value) && inRange(Number(value), rule.min, rule.max) ? null : fail(`a number from ${rule.min} to ${rule.max}`);
    case 'bool':
      return ['0', '1', 'true', 'false'].includes(value) ? null : fail('0, 1, true or false');
    case 'bitrate': {
      const m = /^([0-9]+(?:\.[0-9]+)?)([kKM]?)$/.exec(value);
      const n = m ? Number(m[1]) * (m[2] === 'M' ? 1e6 : m[2] === '' ? 1 : 1e3) : NaN;
      return n >= 1e3 && n <= 1e9 ? null : fail('a bitrate from 1k to 1000M, such as 4000k or 8M');
    }
    case 'enum':
      return rule.values.includes(value) ? null : fail(`one of ${rule.values.join(', ')}`);
    case 'pair': {
      const parts = inParams ? value.split(',') : value.split(/[,:]/);
      const ok = parts.length === 2 && parts.every((p) => isNumber(p) && inRange(Number(p), rule.min, rule.max));
      return ok ? null : fail(`two numbers from ${rule.min} to ${rule.max}, such as 0${inParams ? ',' : ':'}0`);
    }
    case 'flags': {
      if (!/^[+-]/.test(value)) return fail("flags with a sign each, such as +low_delay (without a sign ffmpeg would clear gammity's flags)");
      for (const m of value.matchAll(/([+-])([^+-]*)/g)) {
        const [, sign, name] = m;
        const allowed = sign === '+' ? rule.add : rule.remove;
        if (!allowed.includes(name)) {
          const why =
            name === 'pass1' || name === 'pass2'
              ? ' (two-pass encoding writes statistics files)'
              : name === 'cgop'
                ? " (closed GOPs are gammity's: set open_gop)"
                : name === 'ildct' || name === 'ilme'
                  ? ' (interlacing is the typed setting interlace)'
                  : name === 'global_header'
                    ? " (the container is gammity's)"
                    : '';
          return fail(`flags from +${rule.add.join(' +')} and -${rule.remove.join(' -')}; \`${sign}${name}\` is not allowed${why}`);
        }
      }
      return null;
    }
    case 'params':
      return checkParams(rule.list, value);
  }
}

function checkParams(id: string, value: string): string | null {
  const list = PARAM_LISTS.get(id)!;
  const items = value.split(':');
  if (items.length > table.max_params) return `has more than ${table.max_params} key=value items`;
  const seen = new Set<string>();
  for (const item of items) {
    const eq = item.indexOf('=');
    if (eq < 0) return `has the item \`${item}\` without \`=\`: write key=value items separated by \`:\``;
    const k = item.slice(0, eq);
    const v = item.slice(eq + 1);
    const owned = list.owned.find((o) => o.name === k);
    if (owned) return `must not set \`${k}\`: ${owned.reason}`;
    const spec = list.keys.find((s) => s.name === k);
    if (!spec) return `sets \`${k}\`, which is not in the allowed set of ${list.option} keys (see docs/transcoding.md)`;
    if (seen.has(k)) return `sets \`${k}\` twice`;
    const what = check(spec.rule, v, true);
    if (what) return `sets \`${k}=${v}\`: it ${what}`;
    seen.add(k);
  }
  return null;
}

/** One problem of an argument list: the item it concerns (-1 for the list) and what is wrong. */
export interface ArgProblem {
  index: number;
  message: string;
}

const enc = new TextEncoder();

function shape(arg: string): string | null {
  if (arg === '' || enc.encode(arg).length > EXTRA_ARG_MAX_BYTES) return `each argument must be 1 to ${EXTRA_ARG_MAX_BYTES} bytes`;
  if (![...arg].every((c) => c >= ' ' && c <= '~')) return `${quote(arg)} must be printable ASCII`;
  return null;
}

const article = (t: Track) => (t === 'video' ? 'a video' : 'an audio');
const otherTrack = (t: Track): Track => (t === 'video' ? 'audio' : 'video');

/**
 * The problems of a list of custom ffmpeg arguments, as the server finds them: read with the
 * arity of the allow-list, then checked against the encoder families the stream can end up
 * with (`families`; empty skips that check).
 */
export function extraArgProblems(args: string[], track: Track = 'video', families: Family[] = []): ArgProblem[] {
  const out: ArgProblem[] = [];
  if (args.length > EXTRA_ARGS_MAX) out.push({ index: -1, message: `at most ${EXTRA_ARGS_MAX} arguments are allowed (got ${args.length})` });
  const seen = new Set<string>();
  const parsed: { index: number; name: string; specs: OptionSpec[] }[] = [];
  let i = 0;
  while (i < args.length) {
    const arg = args[i];
    const bad = shape(arg);
    if (bad) {
      out.push({ index: i, message: bad });
      i += 1;
      continue;
    }
    if (!arg.startsWith('-') || isNumber(arg)) {
      out.push({ index: i, message: `${quote(arg)} is a value without an option: start with an option such as -bf` });
      i += 1;
      continue;
    }
    const name = arg.slice(1);
    const specs = specsNamed(track, name);
    if (specs.length === 0) {
      let message: string;
      if (name.includes(':')) message = `${quote(arg)} has a stream specifier: write the plain option, gammity adds the specifier for this stream`;
      else if (REFUSED.has(name)) message = `${quote(arg)} is not allowed: ${REFUSED.get(name)}`;
      else if (specsNamed(otherTrack(track), name).length > 0) message = `${quote(arg)} is ${article(otherTrack(track))} option, not ${article(track)} option`;
      else message = `${quote(arg)} is not in the allowed set of ${track} options (see docs/transcoding.md)`;
      out.push({ index: i, message });
      i += 1;
      const next = args[i];
      if (next !== undefined && (!next.startsWith('-') || isNumber(next))) i += 1;
      continue;
    }
    if (seen.has(name)) out.push({ index: i, message: `${quote(arg)} is given twice` });
    seen.add(name);
    if (specs[0].value === null) {
      parsed.push({ index: i, name, specs });
      i += 1;
      continue;
    }
    if (i + 1 >= args.length) {
      out.push({ index: i, message: `${quote(arg)} needs a value after it` });
      break;
    }
    const value = args[i + 1];
    const badValue = shape(value);
    if (badValue) {
      out.push({ index: i + 1, message: badValue });
      i += 2;
      continue;
    }
    if (value.startsWith('-') && !specs.some((s) => s.value !== null && takesDash(s.value, value))) {
      out.push({ index: i, message: `${quote(arg)} needs a value after it, not the option ${quote(value)}` });
      i += 1;
      continue;
    }
    let accepted: OptionSpec[] = [];
    let wants: string[] = [];
    for (const spec of specs) {
      const rule = spec.value!;
      const unsafe = unsafeValue(value, rule);
      if (unsafe) {
        wants = [`${quote(value)} ${unsafe}: values must not name files or addresses`];
        accepted = [];
        break;
      }
      const what = check(rule, value, false);
      if (what === null) {
        accepted.push(spec);
      } else {
        const fams = spec.families.length === 0 || specs.length === 1 ? '' : ` (${spec.families.map(familyLabel).join(', ')})`;
        const want = `${what}${fams}`;
        if (!wants.includes(want)) wants.push(want);
      }
    }
    if (accepted.length === 0) {
      const message = wants.length === 1 && wants[0].startsWith('"') ? wants[0] : `the value of ${arg} ${wants.join('; or it ')}`;
      out.push({ index: i + 1, message });
    } else {
      parsed.push({ index: i, name, specs: accepted });
    }
    i += 2;
  }
  if (out.length > 0 || families.length === 0) return out;
  for (const p of parsed) {
    if (families.some((f) => p.specs.some((s) => applies(s, f)))) continue;
    const has = p.specs.some((s) => s.families.length === 0) ? [] : [...new Set(p.specs.flatMap((s) => s.families))].sort((a, b) => order(a) - order(b));
    out.push({
      index: p.index,
      message: `"-${p.name}" applies to ${has.map(familyLabel).join(', ')} only; this stream encodes with ${families.map(familyLabel).join(' or ')}`,
    });
  }
  return out;
}

const order = (f: Family) => table.families.findIndex((x) => x.id === f);

/** One line of the argument editor: an option and its value, if it has one. */
export interface ArgRow {
  name: string;
  value: string;
}

/**
 * The list as editor rows, read with the arity of the allow-list: an option the server knows
 * takes the next item as its value even when it starts with `-` (`-flags -loop`,
 * `-dialnorm -24`), as ffmpeg does; an unknown option takes the next item unless it looks like
 * an option.
 */
export function toRows(args: string[], track: Track = 'video'): ArgRow[] {
  const rows: ArgRow[] = [];
  let i = 0;
  while (i < args.length) {
    const arg = args[i];
    if (!arg.startsWith('-') || isNumber(arg)) {
      rows.push({ name: '', value: arg });
      i += 1;
      continue;
    }
    const n = arity(track, arg);
    const next = args[i + 1];
    const takes = next !== undefined && (n === 1 || (n === null && (!next.startsWith('-') || isNumber(next))));
    rows.push({ name: arg, value: takes ? next : '' });
    i += takes ? 2 : 1;
  }
  return rows;
}

/** The rows as the list the config holds (empty cells are left out). */
export function fromRows(rows: ArgRow[]): string[] {
  const out: string[] = [];
  for (const r of rows) {
    if (r.name !== '') out.push(r.name);
    if (r.value !== '') out.push(r.value);
  }
  return out;
}

/** A problem placed at a cell of a row. */
export interface RowProblem {
  row: number;
  field: 'name' | 'value' | 'list';
  message: string;
}

/** The problems of the rows, each at the cell it concerns. */
export function rowProblems(rows: ArgRow[], track: Track = 'video', families: Family[] = []): RowProblem[] {
  const where: { row: number; field: 'name' | 'value' }[] = [];
  rows.forEach((r, row) => {
    if (r.name !== '') where.push({ row, field: 'name' });
    if (r.value !== '') where.push({ row, field: 'value' });
  });
  return extraArgProblems(fromRows(rows), track, families).map((p) => {
    const at = where[p.index];
    return at ? { ...at, message: p.message } : { row: -1, field: 'list' as const, message: p.message };
  });
}

/** The options of a track that apply to at least one of `families`, for the help list. */
export function allowedNames(track: Track, families: Family[]): string[] {
  const names = OPTIONS.filter((s) => s.track === track && (families.length === 0 || families.some((f) => applies(s, f)))).map((s) => `-${s.name}`);
  return [...new Set(names)].sort();
}

// ---- encoder_options ------------------------------------------------------------------------

const EO = table.encoder_options;
const TOOL = "is an option of the ffmpeg program, not of the encoder: ffmpeg reads it with its own meaning (it can write files, add inputs or outputs, or change the timing)";

/** Why an `encoder_options` key is refused (see `encoder_option_refused` on the server). */
export function encoderOptionRefused(key: string): string | null {
  if (REFUSED.has(key)) return REFUSED.get(key)!;
  if (EO.file_options.includes(key)) return 'writes or reads files, or takes a free-form parameter list';
  if (EO.container_options.includes(key)) return "is a container option: the container is gammity's";
  if (EO.tool_options.includes(key) && !EO.tool_options_kept.includes(key)) return TOOL;
  if (key.startsWith('no') && EO.tool_options.includes(key.slice(2))) return TOOL;
  return null;
}

const PARAM_FAMILY: Record<string, Family> = { 'x264-params': 'x264', 'x265-params': 'x265', 'svtav1-params': 'svtav1' };

/**
 * The problems with one encoder option (empty when it is fine), as the server finds them: every
 * key takes one value, so program, container and file options are refused, and parameter lists
 * are checked key by key. `families`: the encoders the stream can end up with (empty: not checked).
 */
export function encoderOptionProblems(key: string, value: string, families: Family[] = []): string[] {
  if (!/^[a-z0-9_-]{1,32}$/.test(key)) return [`The name "${key}" is not allowed. ${ENCODER_KEY_HELP}`];
  const list = (table.param_lists as ParamListSpec[]).find((l) => l.option === key);
  if (list) {
    const own = PARAM_FAMILY[key];
    if (families.length > 0 && !families.includes(own)) return [`"${key}" applies to ${familyLabel(own)} only.`];
    if (enc.encode(value).length > EXTRA_ARG_MAX_BYTES) return [`The value must be at most ${EXTRA_ARG_MAX_BYTES} bytes.`];
    const what = checkParams(list.id, value);
    return what ? [`The value ${what}.`] : [];
  }
  const why = encoderOptionRefused(key);
  if (why) return [`"${key}" is not allowed: it ${why}.`];
  if (!/^[A-Za-z0-9_.:+,-]{1,64}$/.test(value)) return [`The value is not allowed. ${ENCODER_VALUE_HELP}`];
  const unsafe = unsafeValue(value, { kind: 'bool' });
  if (unsafe) return [`The value ${unsafe}: values must not name files or addresses.`];
  if (key === 'flags' && /pass[12]/.test(value)) return ['The flags pass1 and pass2 are not allowed: two-pass encoding writes statistics files.'];
  return [];
}
