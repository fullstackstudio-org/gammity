<script lang="ts">
  // The error heatmap: one row per channel that had problems in the last hour, one cell per
  // minute. Only channels with errors are listed, so it stays readable with hundreds of channels.
  // Severity is colour plus a mark (no signal cells carry a cross), and every cell has a text
  // read-out in its tooltip.
  import type { HistoryBucket } from '../api-types';
  import { clockShort, duration, int } from '../format';
  import { streamHref } from '../router.svelte';

  let {
    buckets,
    now,
    total,
    names,
    title,
  }: {
    /** A heading for the block; the legend sits at its right. */
    title?: string;
    buckets: HistoryBucket[];
    now: number;
    /** Number of configured streams. */
    total: number;
    names: Record<string, string>;
  } = $props();

  const MIN = 60_000;
  const SLOTS = 60;
  const COLLAPSED_ROWS = 25;

  interface Cell {
    cc: number;
    noSignal: number;
  }

  const start = $derived(Math.floor(now / MIN) * MIN - (SLOTS - 1) * MIN);

  const rows = $derived.by(() => {
    const byStream = new Map<string, Cell[]>();
    for (const b of buckets) {
      const slot = Math.floor((b.ts_ms - start) / MIN);
      if (slot < 0 || slot >= SLOTS) continue;
      for (const [id, s] of Object.entries(b.streams)) {
        let cells = byStream.get(id);
        if (!cells) {
          cells = Array.from({ length: SLOTS }, () => ({ cc: 0, noSignal: 0 }));
          byStream.set(id, cells);
        }
        cells[slot].cc += s.cc_errors;
        cells[slot].noSignal += s.no_signal_seconds;
      }
    }
    return [...byStream.entries()]
      .map(([id, cells]) => ({
        id,
        cells,
        cc: cells.reduce((n, c) => n + c.cc, 0),
        noSignal: cells.reduce((n, c) => n + c.noSignal, 0),
      }))
      .sort((a, b) => b.noSignal - a.noSignal || b.cc - a.cc || a.id.localeCompare(b.id));
  });

  let showAll = $state(false);
  const visible = $derived(showAll ? rows : rows.slice(0, COLLAPSED_ROWS));
  const clean = $derived(Math.max(0, total - rows.length));

  /** 0 none, 1 few CC errors, 2 many CC errors, 3 short signal loss, 4 long signal loss. */
  function level(c: Cell): 0 | 1 | 2 | 3 | 4 {
    if (c.noSignal >= 30) return 4;
    if (c.noSignal > 0) return 3;
    if (c.cc >= 10) return 2;
    if (c.cc > 0) return 1;
    return 0;
  }

  function tip(name: string, slot: number, c: Cell): string {
    const when = clockShort(start + slot * MIN);
    if (c.cc === 0 && c.noSignal === 0) return `${name} at ${when}: no errors`;
    const parts: string[] = [];
    if (c.noSignal > 0) parts.push(`${c.noSignal} s no signal`);
    if (c.cc > 0) parts.push(`${int(c.cc)} CC errors`);
    return `${name} at ${when}: ${parts.join(', ')}`;
  }

  const axis = $derived(
    Array.from({ length: SLOTS }, (_, i) => i).filter((i) => i % 10 === 0),
  );
  // Three swatches say it all; the five levels differ by the strength of the same two colours.
  const legend: { level: 0 | 2 | 4; label: string }[] = [
    { level: 0, label: 'No errors' },
    { level: 2, label: 'CC errors' },
    { level: 4, label: 'No signal' },
  ];
</script>

{#snippet swatch(l: 0 | 1 | 2 | 3 | 4)}
  <span class="cell l{l}" aria-hidden="true">
    {#if l >= 3}
      <svg viewBox="0 0 10 10" width="8" height="8"><path d="M2 2l6 6M8 2l-6 6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
    {/if}
  </span>
{/snippet}

<div class="heat">
  <div class="hd">
    {#if title}<h2>{title}</h2>{/if}
    <ul class="legend" aria-label="Legend">
      {#each legend as l (l.level)}
        <li>{@render swatch(l.level)}<span>{l.label}</span></li>
      {/each}
    </ul>
  </div>
  {#if rows.length === 0}
    <p class="none">
      <strong>No errors in the last hour.</strong>
      {#if total > 0}All {int(total)} channels are clean.{/if}
    </p>
  {:else}
    <div class="grid head" aria-hidden="true">
      <span></span>
      <span class="axis">
        {#each axis as i (i)}
          <span class="tick num" style:left="{((i + 0.5) / SLOTS) * 100}%">{clockShort(start + i * MIN)}</span>
        {/each}
      </span>
      <span></span>
    </div>
    <div class="rowsbox" role="list" aria-label="Channels with errors in the last hour">
      {#each visible as row (row.id)}
        {@const name = names[row.id] ?? row.id}
        <div role="listitem"><a class="grid row" href={streamHref(row.id)} title="Open {name}">
          <span class="name">{name}</span>
          <span class="cells">
            {#each row.cells as c, i (i)}
              {@const l = level(c)}
              <span class="cell l{l}" title={tip(name, i, c)}>
                {#if l >= 3}
                  <svg viewBox="0 0 10 10" width="8" height="8" aria-hidden="true"><path d="M2 2l6 6M8 2l-6 6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
                {/if}
              </span>
            {/each}
          </span>
          <span class="sum num">
            {#if row.noSignal > 0}{duration(row.noSignal)} without signal{:else}{int(row.cc)} CC errors{/if}
          </span>
        </a></div>
      {/each}
    </div>
    {#if rows.length > COLLAPSED_ROWS}
      <button type="button" class="btn small more" onclick={() => (showAll = !showAll)}>
        {showAll ? 'Show fewer' : `Show all ${rows.length} channels with errors`}
      </button>
    {/if}
  {/if}

  {#if total > 0 && rows.length > 0}
    <p class="clean num">{int(clean)} {clean === 1 ? 'channel' : 'channels'} without errors, not shown.</p>
  {/if}
</div>

<style>
  .heat {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .hd {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-1) var(--s-5);
  }
  .none {
    margin: 0;
    padding: var(--s-4) 0;
    color: var(--ink-2);
  }
  .none strong {
    color: var(--onair);
    font-weight: 600;
    margin-right: 6px;
  }
  .grid {
    display: grid;
    grid-template-columns: minmax(120px, 200px) minmax(0, 1fr) minmax(120px, 190px);
    align-items: center;
    gap: var(--s-3);
  }
  .head {
    height: 16px;
  }
  .axis {
    position: relative;
    height: 16px;
  }
  .tick {
    position: absolute;
    transform: translateX(-50%);
    font-size: var(--t-small);
    color: var(--ink-2);
  }
  .rowsbox {
    max-height: 520px;
    overflow-y: auto;
  }
  .row {
    padding: 2px var(--s-1);
    margin: 0 calc(var(--s-1) * -1);
    text-decoration: none;
    color: var(--ink);
    border-radius: 4px;
  }
  .row:hover {
    background: var(--frame-bg);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
    font-stretch: var(--w-narrow);
  }
  .cells {
    display: grid;
    grid-template-columns: repeat(60, minmax(0, 1fr));
    gap: 2px;
  }
  .cell {
    display: grid;
    place-items: center;
    height: 12px;
    border-radius: 2px;
    background: #e9edf2;
    color: var(--paper);
  }
  .cell.l1 {
    background: #e6b866;
  }
  .cell.l2 {
    background: var(--warn);
  }
  .cell.l3 {
    background: #dd6a5f;
  }
  .cell.l4 {
    background: var(--alarm);
  }
  .sum {
    font-size: var(--t-meta);
    color: var(--ink-2);
    text-align: right;
    white-space: nowrap;
  }
  .more {
    align-self: flex-start;
  }
  .clean {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-4);
    margin: 0;
    padding: 0;
    list-style: none;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .legend .cell {
    width: 14px;
    height: 12px;
  }
  h2 {
    font-size: var(--t-section);
  }
  @media (max-width: 900px) {
    .grid {
      grid-template-columns: 96px minmax(0, 1fr);
    }
    .grid .sum {
      display: none;
    }
    .head > span:last-child {
      display: none;
    }
  }
</style>
