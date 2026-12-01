<script lang="ts">
  // The left column of the bulk editor page: the streams the change is for, one compact row each
  // with a button to take it out, and "Add streams" that opens the same search and filters as the
  // Streams page. A stream derived by the gammity link is listed but left out of the change.
  import { countOf } from '../bulk.svelte';
  import { live } from '../live.svelte';
  import { markOf, statusOf, STATUS_WORD, type StatusKey } from '../status';
  import type { StreamRow } from '../api-types';
  import { streamSelection as sel } from '../selection.svelte';
  import Icon from './Icon.svelte';
  import Lamp from './Lamp.svelte';
  import Modal from './Modal.svelte';

  let {
    ids,
    /** Streams that are left out of the change: id to reason. */
    left = {},
    onchange,
  }: {
    /** The selection, in config order. */
    ids: string[];
    left?: Record<string, string>;
    /** The selection changed (a row taken out, streams added). */
    onchange: () => void;
  } = $props();

  const rowOf = (id: string): StreamRow | undefined => live.rows[id];

  let narrow = $state('');
  const shown = $derived(
    ids.filter((id) => {
      const q = narrow.trim().toLowerCase();
      if (!q) return true;
      const r = rowOf(id);
      return `${id} ${r?.name ?? ''}`.toLowerCase().includes(q);
    }),
  );

  function take(id: string) {
    const next = new Set(sel.ids);
    next.delete(id);
    sel.ids = next;
    onchange();
  }

  // ---- add streams -------------------------------------------------------------------------

  let adding = $state(false);
  let search = $state('');
  let status = $state<StatusKey | 'all'>('all');
  let category = $state('');
  let tag = $state('');
  let ticked = $state.raw<Set<string>>(new Set());

  const categories = $derived([...new Set(live.streams.map((s) => s.category).filter((c): c is string => !!c))].sort());
  const tags = $derived([...new Set(live.streams.flatMap((s) => s.tags))].sort());

  const candidates = $derived.by(() => {
    const words = search.toLowerCase().split(/\s+/).filter(Boolean);
    return live.streams.filter((s) => {
      if (sel.has(s.id)) return false;
      if (status !== 'all' && statusOf(s) !== status) return false;
      if (category && s.category !== category) return false;
      if (tag && !s.tags.includes(tag)) return false;
      const hay = `${s.id} ${s.name} ${s.category ?? ''} ${s.tags.join(' ')}`.toLowerCase();
      return words.every((w) => hay.includes(w));
    });
  });
  const allTicked = $derived(candidates.length > 0 && candidates.every((s) => ticked.has(s.id)));

  function openAdd() {
    ticked = new Set();
    adding = true;
  }

  function toggle(id: string) {
    const next = new Set(ticked);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    ticked = next;
  }

  function toggleAll() {
    const next = new Set(ticked);
    for (const s of candidates) {
      if (allTicked) next.delete(s.id);
      else next.add(s.id);
    }
    ticked = next;
  }

  function add() {
    const next = new Set(sel.ids);
    for (const id of ticked) next.add(id);
    sel.ids = next;
    adding = false;
    onchange();
  }

  const STATES: (StatusKey | 'all')[] = ['all', 'onair', 'degraded', 'offair', 'waiting', 'disabled'];
  const stateWord = (k: StatusKey | 'all') => (k === 'all' ? 'All states' : (STATUS_WORD[k] ?? k));
</script>

<section class="sel" aria-label="Selected streams">
  <header>
    <h2 class="t-label">{countOf(ids.length, 'stream')}</h2>
    <button type="button" class="btn small" onclick={openAdd}><Icon name="plus" size={14} /> Add streams</button>
  </header>
  {#if ids.length > 8}
    <input class="field compact" type="search" aria-label="Filter the selected streams" placeholder="Filter this list" bind:value={narrow} />
  {/if}
  {#if ids.length === 0}
    <p class="t-small empty">No stream selected. Add streams to edit them together.</p>
  {:else}
    <ul>
      {#each shown as id (id)}
        {@const r = rowOf(id)}
        <li class:left={left[id] !== undefined}>
          {#if r}<Lamp state={markOf(r)} />{/if}
          <span class="name">
            <span class="n">{r?.name ?? id}</span>
            <span class="mono id">{id}</span>
            {#if left[id]}<span class="t-small why">Left out: {left[id]}</span>{/if}
          </span>
          <button type="button" class="x" aria-label="Remove {r?.name ?? id} from the selection" title="Remove from the selection" onclick={() => take(id)}>
            <Icon name="close" size={14} />
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</section>

<Modal title="Add streams" bind:open={adding} wide>
  <div class="add">
    <div class="filters">
      <input class="field" type="search" aria-label="Search streams" placeholder="Search by name, id, tag or category" bind:value={search} />
      <select class="field" aria-label="State" bind:value={status}>
        {#each STATES as k (k)}<option value={k}>{stateWord(k)}</option>{/each}
      </select>
      {#if categories.length > 0}
        <select class="field" aria-label="Category" bind:value={category}>
          <option value="">All categories</option>
          {#each categories as c (c)}<option value={c}>{c}</option>{/each}
        </select>
      {/if}
      {#if tags.length > 0}
        <select class="field" aria-label="Tag" bind:value={tag}>
          <option value="">All tags</option>
          {#each tags as t (t)}<option value={t}>{t}</option>{/each}
        </select>
      {/if}
    </div>
    {#if candidates.length === 0}
      <p class="t-small empty">No other stream matches.</p>
    {:else}
      <label class="check all"><input type="checkbox" checked={allTicked} onchange={toggleAll} /> Select all {candidates.length} listed</label>
      <ul class="pick">
        {#each candidates as s (s.id)}
          <li>
            <label class="check">
              <input type="checkbox" aria-label="Add {s.name}" checked={ticked.has(s.id)} onchange={() => toggle(s.id)} />
              <Lamp state={markOf(s)} />
              <span class="n">{s.name}</span>
              <span class="mono id">{s.id}</span>
              {#if s.category}<span class="t-small cat">{s.category}</span>{/if}
            </label>
          </li>
        {/each}
      </ul>
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (adding = false)}>Cancel</button>
    <button type="button" class="btn primary" disabled={ticked.size === 0} onclick={add}>
      {ticked.size === 0 ? 'Add streams' : `Add ${countOf(ticked.size, 'stream')}`}
    </button>
  {/snippet}
</Modal>

<style>
  .sel {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
    padding: var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--surface);
  }
  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-2);
  }
  h2 {
    margin: 0;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 62vh;
    overflow: auto;
  }
  li {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 5px 2px;
    border-bottom: 1px solid var(--line);
  }
  li.left .n {
    color: var(--ink-3);
  }
  .name {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
  }
  .n {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13.5px;
  }
  .id {
    color: var(--ink-3);
    font-size: 11.5px;
  }
  .why {
    color: var(--caution-ink, var(--ink-2));
  }
  .x {
    all: unset;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border-radius: var(--r-control);
    color: var(--ink-3);
    cursor: pointer;
  }
  .x:hover {
    background: var(--navy-tint);
    color: var(--ink);
  }
  .x:focus-visible {
    outline: 2px solid var(--accent);
  }
  .empty {
    margin: 0;
    color: var(--ink-3);
  }
  .add {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .filters {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .filters input {
    flex: 1 1 220px;
  }
  .pick {
    max-height: 46vh;
  }
  .check {
    display: flex;
    gap: var(--s-2);
    align-items: center;
    font-size: var(--t-meta);
  }
  .all {
    font-weight: 600;
  }
  .cat {
    margin-left: auto;
    color: var(--ink-3);
  }
</style>
