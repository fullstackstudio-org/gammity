// What a config change removes from lists (pure, no I/O): with review off a removal still asks
// first, like deleting a stream does.

type Obj = Record<string, unknown>;

/** A short plain confirmation shown instead of the diff when a direct save has a wide impact. */
export interface QuickConfirm {
  title: string;
  text: string;
  label: string;
}

const isObj = (v: unknown): v is Obj => v !== null && typeof v === 'object' && !Array.isArray(v);

/** What names an entry of a list: its id, name or listen address. */
function entryName(item: Obj): string | null {
  for (const key of ['id', 'name', 'bind']) if (typeof item[key] === 'string' && item[key] !== '') return item[key] as string;
  return null;
}

/**
 * The entries of lists that a change removes (a softcam, a user, a listener), named where they
 * have a name. Like deleting a stream, removing one asks first even with review off.
 */
export function removedEntries(before: unknown, after: unknown, path = ''): string[] {
  if (isObj(before)) {
    const out: string[] = [];
    for (const key of Object.keys(before)) {
      const sub = path === '' ? key : `${path}.${key}`;
      const next = isObj(after) ? after[key] : undefined;
      // A whole list that disappears removes all its entries.
      out.push(...removedEntries(before[key], next === undefined && Array.isArray(before[key]) ? [] : next, sub));
    }
    return out;
  }
  if (Array.isArray(before) && before.some(isObj)) {
    const list = Array.isArray(after) ? after : [];
    const names = list.filter(isObj).map(entryName);
    const out: string[] = [];
    let unnamed = 0;
    for (const item of before) {
      if (!isObj(item)) continue;
      const name = entryName(item);
      if (name === null) unnamed += 1;
      else if (!names.includes(name)) out.push(`${path} ${name}`);
    }
    const unnamedAfter = list.filter((x) => isObj(x) && entryName(x) === null).length;
    for (let i = 0; i < unnamed - unnamedAfter; i += 1) out.push(path);
    return out;
  }
  return [];
}

/** The confirmation of a change that removes list entries. */
export function removalConfirm(removed: string[]): QuickConfirm {
  const n = removed.length;
  const shown = removed.slice(0, 5).join(', ');
  return {
    title: `Remove ${n} ${n === 1 ? 'entry' : 'entries'}?`,
    text: `Saving removes ${shown}${n > 5 ? ` and ${n - 5} more` : ''}.`,
    label: 'Save and remove',
  };
}
