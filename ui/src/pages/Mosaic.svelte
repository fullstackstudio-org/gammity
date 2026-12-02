<script lang="ts">
  // The mosaic: a dense multiviewer wall of every stream's preview (or its picture, or why there
  // is none), filtered by tag or category. Pictures refresh when the server announces a new one
  // (`stream.preview`); a stream with an error gets a red frame and "No signal". Kiosk mode hides
  // the top bar for a wall screen.
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ChannelTile from '../lib/components/ChannelTile.svelte';
  import StreamTile from '../lib/components/StreamTile.svelte';
  import { featureOn } from '../lib/nav';
  import { live } from '../lib/live.svelte';
  import { COLUMN_CHOICES, mosaic } from '../lib/mosaic.svelte';
  import { ATTENTION_RANK, statusOf, tally } from '../lib/status';

  const tagsOn = $derived(featureOn(live.configRaw, 'tags'));
  const tags = $derived([...new Set(live.streams.flatMap((s) => s.tags))].sort());
  const categories = $derived(
    [...new Set(live.streams.map((s) => s.category).filter((c): c is string => !!c))].sort(),
  );

  const shown = $derived.by(() => {
    const f = mosaic.filter;
    let list = live.streams.filter((s) => {
      if (f.startsWith('tag:')) return s.tags.includes(f.slice(4));
      if (f.startsWith('category:')) return s.category === f.slice(9);
      return true;
    });
    if (mosaic.problemsFirst) list = [...list].sort((a, b) => ATTENTION_RANK[statusOf(a)] - ATTENTION_RANK[statusOf(b)]);
    return list;
  });

  const counts = $derived(tally(shown));

  /** A filter that no longer exists falls back to all streams. */
  const filterValid = $derived(
    mosaic.filter === 'all' ||
      (mosaic.filter.startsWith('tag:') && tags.includes(mosaic.filter.slice(4))) ||
      (mosaic.filter.startsWith('category:') && categories.includes(mosaic.filter.slice(9))),
  );

  function onKey(event: KeyboardEvent) {
    if (event.key === 'Escape' && mosaic.kiosk) void mosaic.leaveKiosk();
  }
</script>

<svelte:window onkeydown={onKey} />

{#if !mosaic.kiosk}
  <PageHeader title="Mosaic" context="Every stream at a glance. Pictures refresh as the server makes them.">
    {#snippet actions()}
      <div class="bar">
        <span class="num count">{counts.onair + counts.degraded} of {shown.length} on air{#if counts.offair > 0} · <span class="bad">{counts.offair} off air</span>{/if}</span>
        {#if tagsOn && (categories.length > 0 || tags.length > 0)}
          <label>
            <span class="sr-only">Show</span>
            <select value={filterValid ? mosaic.filter : 'all'} onchange={(e) => mosaic.setFilter((e.currentTarget as HTMLSelectElement).value)}>
              <option value="all">All streams</option>
              {#if categories.length > 0}
                <optgroup label="Category">
                  {#each categories as c (c)}<option value="category:{c}">{c}</option>{/each}
                </optgroup>
              {/if}
              {#if tags.length > 0}
                <optgroup label="Tag">
                  {#each tags as t (t)}<option value="tag:{t}">{t}</option>{/each}
                </optgroup>
              {/if}
            </select>
          </label>
        {/if}
        <label>
          <span class="sr-only">Columns</span>
          <select value={String(mosaic.columns)} onchange={(e) => mosaic.setColumns(Number((e.currentTarget as HTMLSelectElement).value))}>
            {#each COLUMN_CHOICES as n (n)}<option value={String(n)}>{n === 0 ? 'Columns: fit' : `${n} columns`}</option>{/each}
          </select>
        </label>
        <label class="check">
          <input type="checkbox" checked={mosaic.problemsFirst} onchange={(e) => mosaic.setProblemsFirst((e.currentTarget as HTMLInputElement).checked)} />
          Problems first
        </label>
        <button type="button" class="btn" onclick={() => void mosaic.enterKiosk()}>Full screen</button>
      </div>
    {/snippet}
  </PageHeader>
{/if}

<div
  class="wall"
  class:kiosk={mosaic.kiosk}
  style:grid-template-columns={mosaic.columns > 0 ? `repeat(${mosaic.columns}, minmax(0, 1fr))` : undefined}
>
  {#each shown as row (row.id)}
    {#if mosaic.kiosk}<StreamTile {row} wall />{:else}<ChannelTile {row} />{/if}
  {:else}
    <p class="empty">{live.loaded ? 'No streams match this filter.' : 'Loading the streams.'}</p>
  {/each}
</div>

{#if mosaic.kiosk}
  <button type="button" class="leave" onclick={() => void mosaic.leaveKiosk()}>Leave full screen</button>
{/if}

<style>
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3) var(--s-4);
  }
  .bar label {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
  }
  .bar select {
    height: 36px;
    padding: 0 32px 0 12px;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
    color: var(--ink);
    font: inherit;
  }
  .check {
    color: var(--ink);
  }
  .count {
    color: var(--muted);
  }
  .bad {
    color: var(--alarm);
  }
  .wall {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(176px, 1fr));
    gap: var(--s-5) var(--s-4);
    padding: var(--s-5) 28px var(--s-6);
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }
  .wall.kiosk {
    gap: 4px;
    padding: 4px;
    min-height: 100vh;
    box-sizing: border-box;
    background: var(--frame);
    align-content: start;
  }
  .empty {
    grid-column: 1 / -1;
    color: var(--muted);
  }
  .leave {
    position: fixed;
    right: 10px;
    bottom: 10px;
    z-index: 50;
    padding: 4px 10px;
    border: 0;
    border-radius: 4px;
    background: rgb(0 0 0 / 0.55);
    color: #f1f5f4;
    font: inherit;
    font-size: 12.5px;
    opacity: 0;
    cursor: pointer;
    transition: opacity 0.2s;
  }
  .leave:hover,
  .leave:focus-visible {
    opacity: 1;
  }
  @media (max-width: 760px) {
    .wall {
      grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
      padding: 12px 16px 0;
    }
  }
</style>
