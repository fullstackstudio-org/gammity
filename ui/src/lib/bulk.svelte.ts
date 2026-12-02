// Bulk actions on the ticked rows of a list. Config changes are one request (POST /bulk/{entity},
// reviewed first with its dry run, see BulkChange.svelte); runtime actions (restart, switch the
// input, restart an adapter) call the per-item endpoints with a few at a time, so there is
// progress and a result per item.

import { stableJson } from './streamedit';
import { errorText } from './api';
import type { BulkOp } from './bulkedit';
import type { FallbackSpec } from './bulkfallback';

export type BulkEntity = 'streams' | 'multiplexes' | 'adapters' | 'users';

/** The body of POST /bulk/{entity} (and of its /plan). */
export interface BulkBody {
  action: string;
  ids: string[];
  tags?: string[];
  category?: string | null;
  /** The `edit` action: what to change on every stream. */
  operations?: BulkOp[];
  /** `edit`: what a stream does that has nothing for an operation to change. */
  on_missing?: 'skip' | 'error';
  /** `set_fallback`: the picture or video of the media library, or none. */
  fallback?: { kind: 'picture' | 'video' | 'none'; media?: string; text?: string };
  /** `set_fallback`: the same change with the path of the file, for the diff of the review (not sent). */
  preview?: FallbackSpec;
}

export interface ItemResult {
  id: string;
  ok: boolean;
  /** Why it did not work, or why it was skipped. */
  error?: string;
  skipped?: boolean;
}

/** `3 streams`, `1 user`. */
export function countOf(n: number, noun: string): string {
  return `${n} ${n === 1 ? noun : `${noun}s`}`;
}

/**
 * Runs `work` for every id, `concurrency` at a time, and reports progress. A thrown error is the
 * result of that id; a returned string means "skipped" with that reason.
 */
export async function runEach(
  ids: string[],
  work: (id: string) => Promise<string | void>,
  progress: (done: number, total: number) => void,
  concurrency = 4,
): Promise<ItemResult[]> {
  const results = new Map<string, ItemResult>();
  const queue = ids.slice();
  let done = 0;
  progress(0, ids.length);
  async function worker() {
    for (let id = queue.shift(); id !== undefined; id = queue.shift()) {
      try {
        const skipped = await work(id);
        results.set(id, typeof skipped === 'string' ? { id, ok: false, skipped: true, error: skipped } : { id, ok: true });
      } catch (e) {
        results.set(id, { id, ok: false, error: errorText(e) });
      }
      done += 1;
      progress(done, ids.length);
    }
  }
  await Promise.all(Array.from({ length: Math.min(concurrency, Math.max(1, ids.length)) }, worker));
  return ids.map((id) => results.get(id) ?? { id, ok: false, error: 'not run' });
}

/** Live state of a running bulk action, for the bar. */
export class Runner {
  running = $state(false);
  label = $state('');
  done = $state(0);
  total = $state(0);
  results = $state.raw<ItemResult[]>([]);

  /** Runs the action; `after` gets the results (to clear the ticks of what worked). */
  async run(label: string, ids: string[], work: (id: string) => Promise<string | void>, concurrency = 4): Promise<ItemResult[]> {
    this.running = true;
    this.label = label;
    this.results = [];
    const results = await runEach(ids, work, (d, t) => {
      this.done = d;
      this.total = t;
    }, concurrency);
    this.results = results;
    this.running = false;
    return results;
  }

  get failed(): ItemResult[] {
    return this.results.filter((r) => !r.ok);
  }

  dismiss() {
    this.results = [];
  }
}

type Obj = Record<string, unknown>;

/** The entries of the config list of `entity` for `ids`, from the config the dashboard shows. */
function entriesOf(config: unknown, entity: BulkEntity, ids: string[]): Obj[] {
  const list = ((config as Obj | null)?.[entity] ?? []) as Obj[];
  const key = entity === 'users' ? 'name' : 'id';
  return ids.map((id) => list.find((e) => e[key] === id)).filter((e): e is Obj => e !== undefined);
}

/**
 * What the change does to the entries, for the diff of the review: the settings it touches
 * before and after (a removal lists the entries by name), as the server will apply it.
 */
export function previewChange(config: unknown, entity: BulkEntity, body: BulkBody): { before: string; after: string } {
  const key = entity === 'users' ? 'name' : 'id';
  const before: Obj = {};
  const after: Obj = {};
  for (const entry of entriesOf(config, entity, body.ids)) {
    const id = String(entry[key]);
    const tags = (entry.tags as string[] | undefined) ?? [];
    const wanted = (body.tags ?? []).map((t) => t.trim()).filter(Boolean);
    switch (body.action) {
      case 'enable':
      case 'disable':
        before[id] = { enabled: entry.enabled ?? true };
        after[id] = { enabled: body.action === 'enable' };
        break;
      case 'set_tags':
      case 'add_tags':
      case 'remove_tags': {
        before[id] = { tags };
        after[id] = {
          tags:
            body.action === 'set_tags'
              ? [...new Set(wanted)]
              : body.action === 'add_tags'
                ? [...new Set([...tags, ...wanted])]
                : tags.filter((t) => !wanted.includes(t)),
        };
        break;
      }
      case 'set_category':
        before[id] = { category: entry.category ?? null };
        after[id] = { category: body.category?.trim() ? body.category.trim() : null };
        break;
      case 'delete':
        before[id] = { removed: entry.name ?? id };
        break;
      default:
        break;
    }
  }
  return { before: stableJson(before, 2), after: stableJson(after, 2) };
}

/** A download of `value` as a JSON file. */
export function downloadJson(name: string, value: unknown) {
  const url = URL.createObjectURL(new Blob([`${JSON.stringify(value, null, 2)}\n`], { type: 'application/json' }));
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
