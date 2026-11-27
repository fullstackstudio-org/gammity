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
  }: {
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
  const legend: { level: 0 | 1 | 2 | 3 | 4; label: string }[] = [
    { level: 0, label: 'No errors' },
    { level: 1, label: 'Fewer than 10 CC errors' },
    { level: 2, label: '10 or more CC errors' },
    { level: 3, label: 'No signal, shorter than 30 s' },
    { level: 4, label: 'No signal, 30 s or longer' },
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

  <div class="foot">
    <ul class="legend">
      {#each legend as l (l.level)}
        <li>{@render swatch(l.level)}<span>{l.label}</span></li>
      {/each}
    </ul>
    {#if total > 0 && rows.length > 0}
      <span class="clean num">{int(clean)} {clean === 1 ? 'channel' : 'channels'} without errors, not shown</span>
    {/if}
  </div>
</div>

<style>
  .heat {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .none {
    margin: 0;
    padding: 28px 8px;
    text-align: center;
    color: var(--muted);
    border: 1px dashed var(--line);
    border-radius: 6px;
  }
  .none strong {
    color: var(--onair);
    margin-right: 6px;
  }
  .grid {
    display: grid;
    grid-template-columns: minmax(120px, 210px) minmax(0, 1fr) minmax(120px, 170px);
    align-items: center;
    gap: 14px;
  }
  .head {
    height: 18px;
  }
  .axis {
    position: relative;
    height: 18px;
  }
  .tick {
    position: absolute;
    transform: translateX(-50%);
    font-size: 12px;
    color: var(--muted);
  }
  .rowsbox {
    max-height: 560px;
    overflow-y: auto;
  }
  .row {
    padding: 3px 0;
    text-decoration: none;
    color: var(--ink);
    border-radius: 4px;
  }
  .row:hover {
    background: color-mix(in srgb, var(--accent) 5%, transparent);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .cells {
    display: grid;
    grid-template-columns: repeat(60, minmax(0, 1fr));
    gap: 2px;
  }
  .cell {
    display: grid;
    place-items: center;
    height: 20px;
    border-radius: 2px;
    background: color-mix(in srgb, var(--line) 55%, var(--surface));
    color: var(--on-accent);
  }
  .cell.l1 {
    background: color-mix(in srgb, var(--caution) 45%, var(--surface));
  }
  .cell.l2 {
    background: var(--caution);
  }
  .cell.l3 {
    background: color-mix(in srgb, var(--alarm) 72%, var(--surface));
  }
  .cell.l4 {
    background: var(--alarm);
  }
  .sum {
    font-size: 13px;
    color: var(--muted);
    text-align: right;
    white-space: nowrap;
  }
  .more {
    align-self: flex-start;
  }
  .foot {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 24px;
    padding-top: 6px;
    border-top: 1px solid var(--line);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 18px;
    margin: 0;
    padding: 0;
    list-style: none;
    font-size: 13px;
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: 7px;
  }
  .legend .cell {
    width: 18px;
    height: 14px;
  }
  .clean {
    font-size: 13px;
    color: var(--muted);
  }
  @media (max-width: 900px) {
    .grid {
      grid-template-columns: 110px minmax(0, 1fr);
    }
    .grid .sum {
      display: none;
    }
    .head > span:last-child {
      display: none;
    }
  }
</style>
