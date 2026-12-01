// Ids edited in the Settings forms: which lists of the config hold entries with an id that other
// settings refer to, and what a change of such an id sends to the server. The server rewrites
// the references (POST /config/rename-id, the one place that knows them), so the review dialog
// shows the whole change and nothing is written before it is confirmed.
//
// No imports: the Playwright tests load this file too.

/** The lists a Settings form edits whose entries are referred to by id: path -> kind of id. */
export const ID_LISTS: Record<string, string> = {
  softcam: 'softcam',
  cas: 'cas',
  'auth.backends': 'auth_backend',
  'epg.sources': 'epg_source',
};

export interface IdRename {
  kind: string;
  old: string;
  new: string;
}

type Obj = Record<string, unknown>;

const listAt = (root: unknown, path: string): Obj[] => {
  let cur: unknown = root;
  for (const key of path.split('.')) {
    if (cur === null || typeof cur !== 'object') return [];
    cur = (cur as Obj)[key];
  }
  return Array.isArray(cur) ? (cur as Obj[]) : [];
};

/** Remembers the id every entry of the id lists has now: what a later rename is measured against. */
export function rememberIds(root: unknown, originals: WeakMap<object, string>): void {
  for (const path of Object.keys(ID_LISTS)) {
    for (const entry of listAt(root, path)) {
      if (entry && typeof entry === 'object' && typeof entry.id === 'string' && !originals.has(entry)) {
        originals.set(entry, entry.id);
      }
    }
  }
}

/** The renames the edits make: entries whose id differs from the one remembered for them. */
export function pendingRenames(root: unknown, originals: WeakMap<object, string>): IdRename[] {
  const out: IdRename[] = [];
  for (const [path, kind] of Object.entries(ID_LISTS)) {
    for (const entry of listAt(root, path)) {
      const old = entry && typeof entry === 'object' ? originals.get(entry) : undefined;
      if (old !== undefined && typeof entry.id === 'string' && entry.id !== '' && entry.id !== old) {
        out.push({ kind, old, new: entry.id });
      }
    }
  }
  return out;
}

/**
 * Remembers ids after the edits were put on a newer config: an entry whose id is the target of a
 * pending rename is remembered under the id it had before, every other entry under its own id.
 */
export function restoreIds(root: unknown, originals: WeakMap<object, string>, renames: IdRename[]): void {
  for (const [path, kind] of Object.entries(ID_LISTS)) {
    for (const entry of listAt(root, path)) {
      if (!entry || typeof entry !== 'object' || typeof entry.id !== 'string') continue;
      const hit = renames.find((r) => r.kind === kind && r.new === entry.id);
      originals.set(entry, hit ? hit.old : entry.id);
    }
  }
}
