// Ids of config entries (streams, adapters, softcams, ...): what a new entry starts with and how
// the id follows the name while the person has not typed an id of their own.
//
// No imports: the Playwright tests load this file too.

/** The rule every id of the config follows (the schema and the validation use the same one). */
export const ID_PATTERN = /^[a-z0-9][a-z0-9_-]{0,63}$/;

/** The longest id. */
const MAX_LEN = 64;

/** `Sky News HD` -> `sky-news-hd`: lowercase letters and digits, runs of anything else become one `-`. */
export function slugId(text: string): string {
  const slug = text
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
  return slug.slice(0, MAX_LEN).replace(/-+$/, '');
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

/** Keeps the id of an entry in step with its name until the id is edited by hand. */
export class IdFollower {
  /** The id this follower last wrote; a different id in the entry means the person typed one. */
  private last: string;
  private done = false;

  constructor(
    /** The numbered id the entry starts with, used while there is no name. */
    private readonly fallback: string,
  ) {
    this.last = fallback;
  }

  /** Whether the person has taken over the id. */
  get stopped(): boolean {
    return this.done;
  }

  /**
   * The id the entry should have now, or null when it has nothing to change: the id was edited by
   * hand (the follower stops for good) or is already right.
   */
  next(current: unknown, name: unknown, taken: Iterable<string>): string | null {
    if (this.done) return null;
    if (current !== this.last) {
      this.done = true;
      return null;
    }
    const want = idFromName(name, this.fallback, taken);
    if (want === current) return null;
    this.last = want;
    return want;
  }
}
