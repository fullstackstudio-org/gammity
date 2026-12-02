// Ids of config entries (streams, adapters, softcams, ...): what a new entry starts with and how
// the id follows the name while the person has not typed an id of their own.
//
// The same rules, with the same test cases, are in `gammity_config::ids` (Rust), which the API
// uses to give a new entry an id when the request has none.
//
//   uniqueId('hls', ['hls'])          -> 'hls-2'    typed entries (outputs, inputs): hls, hls-2
//   numberedId('stream', [])          -> 'stream-1' entries without a name
//   idFromName('NPO 1', 'stream-1')   -> 'npo-1'    the slug of the name, once there is one
//
// No imports: the Playwright tests and the unit tests load this file too.

/** The rule every id of the config follows (the schema and the validation use the same one). */
export const ID_PATTERN = /^[a-z0-9][a-z0-9_-]{0,63}$/;

/** The longest id. */
const MAX_LEN = 64;

/** Letters that do not decompose into a letter and an accent (mirrors `fold` in `gammity_config::ids`). */
const FOLD: Record<string, string> = { ß: 'ss', æ: 'ae', œ: 'oe', ø: 'o', đ: 'd', ł: 'l', ı: 'i' };

/** `Sky News HD` -> `sky-news-hd`: lowercase letters and digits, runs of anything else become one `-`. */
export function slugId(text: string): string {
  const slug = text
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[ßæœøđłı]/g, (c) => FOLD[c])
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return slug.slice(0, MAX_LEN).replace(/-+$/, '');
}

/** What a typed entry (an input or output) of type `tag` is called: its type, `http_ts` as `http`. */
export function typeBase(tag: string): string {
  if (tag === 'http_ts') return 'http';
  return ID_PATTERN.test(tag) ? tag : slugId(tag);
}

/** Whether `id` is one that `typeBase(tag)` and `uniqueId` made (`hls`, `hls-2`): not typed by hand. */
export function isTypeId(id: string, tag: string): boolean {
  const base = typeBase(tag);
  return id === base || (id.startsWith(`${base}-`) && /^\d+$/.test(id.slice(base.length + 1)));
}

/** `base`, else `base-2`, `base-3`, ... : the first not in `taken`. */
export function uniqueId(base: string, taken: Iterable<string>): string {
  const used = new Set(taken);
  const root = base === '' ? 'item' : base.slice(0, MAX_LEN - 4);
  if (!used.has(root)) return root;
  for (let n = 2; ; n += 1) {
    const id = `${root}-${n}`;
    if (!used.has(id)) return id;
  }
}

/** `base-1`, `base-2`, ... : the first not in `taken` (what a new entry without a name starts with). */
export function numberedId(base: string, taken: Iterable<string>): string {
  const used = new Set(taken);
  const root = slugId(base) || 'item';
  for (let n = 1; ; n += 1) {
    const id = `${root.slice(0, MAX_LEN - 5)}-${n}`;
    if (!used.has(id)) return id;
  }
}

/**
 * The id that follows the name of an entry: the slug of the name when there is one (made unique
 * among `taken`), else `fallback` (the numbered id the entry started with).
 */
export function idFromName(name: unknown, fallback: string, taken: Iterable<string>): string {
  const slug = typeof name === 'string' ? slugId(name) : '';
  return slug === '' ? fallback : uniqueId(slug, taken);
}

/** The id of a new entry: the slug of its name (made unique), else `noun-1`, `noun-2`, ... (`id_from_name` in Rust). */
export function newEntryId(name: unknown, noun: string, taken: Iterable<string>): string {
  const used = [...taken];
  return idFromName(name, numberedId(noun, used), used);
}

/** Keeps the id of an entry in step with its name until the id is edited by hand. */
export class IdFollower {
  /** The id this follower last wrote; a different id in the entry means the person typed one. */
  private last: string;
  private done = false;
  /** The numbered id the entry starts with, used while there is no name. */
  private readonly fallback: string;

  constructor(fallback: string) {
    this.fallback = fallback;
    this.last = fallback;
  }

  /** Whether the person has taken over the id. */
  get stopped(): boolean {
    return this.done;
  }

  /**
   * The id the entry should have now, or null when it has nothing to change: the id was edited by
   * hand (the follower stops for good) or is already right. `fallback`, when given, replaces the id
   * the entry started with while there is no name (an adapter: its system and frequency now).
   */
  next(current: unknown, name: unknown, taken: Iterable<string>, fallback?: string): string | null {
    if (this.done) return null;
    if (current !== this.last) {
      this.done = true;
      return null;
    }
    const want = idFromName(name, fallback ?? this.fallback, taken);
    if (want === current) return null;
    this.last = want;
    return want;
  }
}
