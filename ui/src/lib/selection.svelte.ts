// The rows ticked in a list, for the bulk actions: click toggles one, shift-click ticks the range
// from the last click, and the select-all box takes the rows as listed (so the filters decide what
// "all" is). Escape clears (see BulkBar).

export class Selection {
  ids = $state.raw<Set<string>>(new Set());
  private anchor: string | null = null;

  get count(): number {
    return this.ids.size;
  }

  has(id: string): boolean {
    return this.ids.has(id);
  }

  /** A click on the checkbox of `id`; `order` is the ids as listed, for the shift-click range. */
  click(id: string, order: string[], shift: boolean) {
    const next = new Set(this.ids);
    const from = this.anchor === null ? -1 : order.indexOf(this.anchor);
    const to = order.indexOf(id);
    if (shift && from >= 0 && to >= 0) {
      const [lo, hi] = from < to ? [from, to] : [to, from];
      for (let i = lo; i <= hi; i += 1) next.add(order[i]);
    } else if (next.has(id)) {
      next.delete(id);
    } else {
      next.add(id);
    }
    this.anchor = id;
    this.ids = next;
  }

  /** Whether every id of `order` is ticked (and there is at least one). */
  all(order: string[]): boolean {
    return order.length > 0 && order.every((id) => this.ids.has(id));
  }

  /** Ticks all of `order`, or unticks them when all are ticked already. */
  toggleAll(order: string[]) {
    const next = new Set(this.ids);
    if (this.all(order)) for (const id of order) next.delete(id);
    else for (const id of order) next.add(id);
    this.anchor = null;
    this.ids = next;
  }

  clear() {
    this.anchor = null;
    if (this.ids.size > 0) this.ids = new Set();
  }

  /** Drops ids that are no longer listed (a deleted stream, an ended session). */
  prune(existing: Iterable<string>) {
    const keep = new Set(existing);
    const next = new Set([...this.ids].filter((id) => keep.has(id)));
    if (next.size !== this.ids.size) this.ids = next;
  }

  /** The ticked ids in the order of `order`. */
  in(order: string[]): string[] {
    return order.filter((id) => this.ids.has(id));
  }
}

/**
 * The ticked streams, shared by the Streams page and the bulk editor page: "Edit n streams" and
 * "Back to the streams" keep the same selection, and a selection too long for an address lives
 * here only.
 */
export const streamSelection = new Selection();
