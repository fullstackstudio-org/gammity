<script lang="ts">
  // The status board: the counts of the five stream states in type, and under them one lamp per
  // stream, grouped by category, like the tally row of a multiviewer. The counts are the filter
  // toggles (click "9 off air" to list those streams); a lamp opens its stream. The lamps are one
  // keyboard grid: Tab enters it, the arrow keys move between lamps, Enter opens.
  //
  // Density follows the number of streams: 14 px lamps up to 80 streams, 10 px up to 200, 6 px up
  // to 600, and above that one stacked bar per category.
  import type { StreamRow } from '../api-types';
  import { streamHref } from '../router.svelte';
  import {
    markOf,
    statusOf,
    STATUS_ORDER,
    STATUS_WORD,
    tally,
    type StatusKey,
  } from '../status';
  import { int } from '../format';
  import Lamp from './Lamp.svelte';
  import type { MarkState } from './StatusMark.svelte';

  let {
    rows,
    filter = 'all',
    onfilter,
    compact = false,
  }: {
    rows: StreamRow[];
    /** The state the list is filtered on, or `all`. */
    filter?: StatusKey | 'all';
    /** Called with a state to filter on it, or `all` to clear. Without it the counts are plain text. */
    onfilter?: (next: StatusKey | 'all') => void;
    /** Tighter: for the stream list, where the rows below are what matters. */
    compact?: boolean;
  } = $props();

  const counts = $derived(tally(rows));
  const markFor: Record<StatusKey, MarkState> = {
    onair: 'onair',
    degraded: 'degraded',
    waiting: 'starting',
    offair: 'error',
    disabled: 'off',
  };
  const tints: Record<StatusKey, string> = {
    onair: 'var(--onair-tint)',
    degraded: 'var(--warn-tint)',
    waiting: 'var(--wait-tint)',
    offair: 'var(--alarm-tint)',
    disabled: 'var(--off-tint)',
  };

  interface Group {
    name: string;
    rows: StreamRow[];
    counts: ReturnType<typeof tally>;
  }

  const groups = $derived.by((): Group[] => {
    const by = new Map<string, StreamRow[]>();
    for (const r of rows) {
      const key = r.category?.trim() ?? '';
      const list = by.get(key);
      if (list) list.push(r);
      else by.set(key, [r]);
    }
    return [...by.entries()]
      .sort(([a], [b]) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b, 'en', { numeric: true })))
      .map(([name, list]) => ({ name, rows: list, counts: tally(list) }));
  });
  const captions = $derived(groups.length > 1 || (groups.length === 1 && groups[0].name !== ''));

  const size = $derived(rows.length <= 80 ? (compact ? 12 : 14) : rows.length <= 200 ? 10 : 6);
  const bars = $derived(rows.length > 600);

  function pick(key: StatusKey) {
    if (!onfilter) return;
    onfilter(filter === key ? 'all' : key);
  }

  // The state change tint: a lamp whose stream changed state glows once (2.10).
  let previous = new Map<string, StatusKey>();
  let flashed = $state<Record<string, boolean>>({});
  $effect(() => {
    const next = new Map(rows.map((r) => [r.id, statusOf(r)] as const));
    if (previous.size > 0) {
      for (const [id, key] of next) {
        if (previous.has(id) && previous.get(id) !== key) {
          flashed[id] = true;
          window.setTimeout(() => delete flashed[id], 1300);
        }
      }
    }
    previous = next;
  });

  // The lamps as a keyboard grid with a roving tab stop.
  let strip = $state<HTMLDivElement>();
  let stop = $state<string | undefined>(undefined);
  const firstId = $derived(rows[0]?.id);

  function lamps(): HTMLAnchorElement[] {
    return strip ? [...strip.querySelectorAll<HTMLAnchorElement>('a.lamp')] : [];
  }

  function move(from: HTMLAnchorElement, key: string) {
    const all = lamps();
    const i = all.indexOf(from);
    let to: HTMLAnchorElement | undefined;
    if (key === 'ArrowRight') to = all[i + 1];
    else if (key === 'ArrowLeft') to = all[i - 1];
    else if (key === 'Home') to = all[0];
    else if (key === 'End') to = all[all.length - 1];
    else {
      // Up and down: the nearest lamp in the next row above or below, by horizontal position.
      const r = from.getBoundingClientRect();
      const cx = r.left + r.width / 2;
      const down = key === 'ArrowDown';
      const others = all
        .map((el) => ({ el, rect: el.getBoundingClientRect() }))
        .filter(({ rect }) => (down ? rect.top > r.bottom - 1 : rect.bottom < r.top + 1));
      if (others.length > 0) {
        const rowTop = down ? Math.min(...others.map((o) => o.rect.top)) : Math.max(...others.map((o) => o.rect.top));
        to = others
          .filter((o) => Math.abs(o.rect.top - rowTop) < 3)
          .sort((a, b) => Math.abs(a.rect.left + a.rect.width / 2 - cx) - Math.abs(b.rect.left + b.rect.width / 2 - cx))[0]?.el;
      }
    }
    if (to) {
      to.focus();
      stop = to.dataset.id;
    }
  }

  function onkeydown(e: KeyboardEvent) {
    if (!['ArrowRight', 'ArrowLeft', 'ArrowUp', 'ArrowDown', 'Home', 'End'].includes(e.key)) return;
    const el = (e.target as Element).closest?.('a.lamp') as HTMLAnchorElement | null;
    if (!el) return;
    e.preventDefault();
    move(el, e.key);
  }

  const title = (r: StreamRow) => {
    const key = statusOf(r);
    const issue = r.issue ? `: ${r.issue}` : '';
    return `${r.name}, ${STATUS_WORD[key].toLowerCase()}${issue}`;
  };

  const share = (g: Group, k: StatusKey) => (g.counts.total === 0 ? 0 : (g.counts[k] / g.counts.total) * 100);
</script>

<section class="board" class:compact aria-label="Stream status">
  <div class="line">
    <span class="total num"><strong>{int(counts.total)}</strong> {counts.total === 1 ? 'stream' : 'streams'}</span>
    <div class="counts" role="group" aria-label="Filter by status">
      {#each STATUS_ORDER as key (key)}
        {@const n = counts[key]}
        <button
          type="button"
          class="count k-{key}"
          class:zero={n === 0}
          aria-pressed={filter === key}
          disabled={!onfilter || (n === 0 && filter !== key)}
          onclick={() => pick(key)}
        >
          <Lamp state={markFor[key]} size={10} />
          <strong class="num">{int(n)}</strong>
          <span class="w">{STATUS_WORD[key].toLowerCase()}</span>
        </button>
      {/each}
    </div>
    {#if filter !== 'all' && onfilter}
      <button type="button" class="clear" onclick={() => onfilter?.('all')}>Show all</button>
    {/if}
  </div>

  {#if rows.length > 0}
    {#if bars}
      <ul class="bars" aria-label="Streams per category">
        {#each groups as g (g.name)}
          <li>
            <span class="cap">{g.name || 'Other'}</span>
            <span class="bar" role="img" aria-label="{g.name || 'Other'}: {STATUS_ORDER.filter((k) => g.counts[k] > 0).map((k) => `${g.counts[k]} ${STATUS_WORD[k].toLowerCase()}`).join(', ')}">
              {#each STATUS_ORDER as k (k)}
                {#if g.counts[k] > 0}<span class="seg-{k}" style:width="{share(g, k)}%"></span>{/if}
              {/each}
            </span>
            <span class="t-small num">{int(g.counts.total)}</span>
          </li>
        {/each}
      </ul>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div class="strip" bind:this={strip} role="group" aria-label="Streams, one lamp each. Arrow keys move between them." {onkeydown}>
        {#each groups as g (g.name)}
          <div class="grp">
            {#if captions}<span class="cap">{g.name || 'Other'}</span>{/if}
            <div class="lamps" style:--lamp="{size}px">
              {#each g.rows as r (r.id)}
                {@const key = statusOf(r)}
                <a
                  class="lamp"
                  class:dim={filter !== 'all' && filter !== key}
                  class:state-fade={flashed[r.id]}
                  href={streamHref(r.id)}
                  data-id={r.id}
                  data-state={key}
                  style:--state-tint={tints[key]}
                  tabindex={(stop ?? firstId) === r.id ? 0 : -1}
                  title={title(r)}
                  aria-label={title(r)}
                  onfocus={() => (stop = r.id)}
                >
                  <Lamp state={markOf(r)} {size} />
                </a>
              {/each}
            </div>
          </div>
        {/each}
      </div>
    {/if}
  {/if}
</section>

<style>
  .board {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding: var(--s-4);
    background: var(--sunk);
    border-radius: var(--r-panel);
  }
  /* Compact: counts and lamps share one line while they fit. */
  .board.compact {
    flex-direction: row;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-1) var(--s-5);
    padding: var(--s-1) var(--s-3);
  }
  .compact .strip {
    flex: 1 1 260px;
    justify-content: flex-end;
    align-items: center;
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
  }
  .total {
    font-size: var(--t-figure);
    line-height: 24px;
    font-stretch: var(--w-narrow);
    color: var(--ink-2);
  }
  .total strong {
    color: var(--ink);
    font-weight: 600;
  }
  .compact .total {
    font-size: var(--t-body);
  }
  .counts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1);
  }
  .count {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-height: 32px;
    padding: 0 var(--s-3);
    border: 1px solid transparent;
    border-radius: var(--r-control);
    background: transparent;
    color: var(--ink);
    font: inherit;
    font-size: var(--t-body);
    font-stretch: var(--w-narrow);
    cursor: pointer;
    transition: background-color 120ms ease, border-color 120ms ease;
  }
  .compact .count {
    min-height: 28px;
  }
  .count strong {
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
  }
  .compact .count strong {
    font-size: var(--t-body);
  }
  .count .w {
    color: var(--ink-2);
  }
  .count.zero strong,
  .count.zero .w {
    color: var(--ink-3);
    font-weight: 400;
  }
  .count:disabled {
    cursor: default;
  }
  @media (hover: hover) {
    .count:hover:not(:disabled) {
      background: var(--paper);
      border-color: var(--line-strong);
    }
  }
  .count[aria-pressed='true'] {
    background: var(--navy-tint);
    border-color: var(--navy-edge);
  }
  .count.k-offair:not(.zero) strong {
    color: var(--alarm);
  }
  .clear {
    all: unset;
    cursor: pointer;
    color: var(--navy);
    font-size: var(--t-meta);
    font-weight: 500;
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .clear:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  .strip {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: var(--s-3) var(--s-5);
  }
  .grp {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .cap {
    font-size: var(--t-small);
    line-height: 16px;
    font-weight: 500;
    font-stretch: var(--w-narrow);
    color: var(--ink-2);
  }
  .lamps {
    display: flex;
    flex-wrap: wrap;
    gap: 2px;
  }
  .lamp {
    display: grid;
    place-items: center;
    padding: 3px;
    border-radius: 4px;
    transition: opacity 120ms ease, background-color 120ms ease;
  }
  .compact .lamp {
    padding: 2px;
  }
  .lamp.dim {
    opacity: 0.22;
  }
  @media (hover: hover) {
    .lamp:hover {
      background: var(--paper);
      box-shadow: 0 0 0 1px var(--line-strong);
    }
  }
  .bars {
    display: grid;
    gap: var(--s-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .bars li {
    display: grid;
    grid-template-columns: minmax(6rem, 14rem) 1fr 3rem;
    align-items: center;
    gap: var(--s-3);
  }
  .bar {
    display: flex;
    height: 10px;
    border-radius: 2px;
    overflow: hidden;
    background: var(--off-tint);
  }
  .seg-onair {
    background: var(--onair);
  }
  .seg-degraded {
    background: var(--warn);
  }
  .seg-waiting {
    background: var(--wait);
  }
  .seg-offair {
    background: var(--alarm);
  }
  .seg-disabled {
    background: var(--off);
  }
  @media (max-width: 640px) {
    .board {
      padding: var(--s-3);
    }
    .count {
      padding: 0 var(--s-2);
    }
  }
</style>
