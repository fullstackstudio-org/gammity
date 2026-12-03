<script lang="ts">
  // A picker for several streams: a search field, then compact rows like the Streams list (status
  // lamp, display name, id muted, video codec) of which the whole row selects. "Select shown" and
  // "Clear" act on what the search shows, the count says how many are picked. The list scrolls on
  // its own and fades out at the bottom while there is more below. A stream that cannot be picked
  // stays in the list, muted, with the reason.
  import { live } from '../live.svelte';
  import { markOf } from '../status';
  import Icon from './Icon.svelte';
  import Lamp from './Lamp.svelte';

  export interface PickItem {
    id: string;
    name: string;
    /** Why it cannot be picked; null (or absent) when it can. */
    reason?: string | null;
  }

  let {
    items,
    selected = $bindable([]),
    label = 'Streams',
    height = 240,
  }: {
    items: PickItem[];
    /** The picked ids. */
    selected: string[];
    label?: string;
    /** Height of the list in px before it scrolls. */
    height?: number;
  } = $props();

  let query = $state('');
  let scroller = $state<HTMLElement>();
  let more = $state(false);

  const shown = $derived.by(() => {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    return items.filter((i) => {
      const hay = `${i.id} ${i.name}`.toLowerCase();
      return words.every((w) => hay.includes(w));
    });
  });
  const pickable = $derived(shown.filter((i) => !i.reason));
  const chosen = $derived(new Set(selected));
  const allShown = $derived(pickable.length > 0 && pickable.every((i) => chosen.has(i.id)));
  const count = $derived(items.filter((i) => !i.reason && chosen.has(i.id)).length);

  function toggle(id: string) {
    selected = chosen.has(id) ? selected.filter((x) => x !== id) : [...selected, id];
  }
  function selectShown() {
    const next = new Set(selected);
    for (const i of pickable) next.add(i.id);
    selected = [...next];
  }
  function clear() {
    selected = [];
  }

  function measure() {
    if (scroller) more = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight > 4;
  }
  $effect(() => {
    void shown.length;
    queueMicrotask(measure);
  });
</script>

<div class="pick">
  <div class="bar">
    <label class="search">
      <Icon name="search" size={15} />
      <input type="search" placeholder="Search by name or id" aria-label="Search {label.toLowerCase()}" bind:value={query} />
    </label>
    <span class="count" aria-live="polite">{count} selected</span>
    <button type="button" class="link" onclick={selectShown} disabled={pickable.length === 0 || allShown}>Select shown</button>
    <button type="button" class="link" onclick={clear} disabled={selected.length === 0}>Clear</button>
  </div>
  <div class="scroll" class:more bind:this={scroller} onscroll={measure} style:max-height="{height}px" role="group" aria-label={label}>
    {#each shown as i (i.id)}
      {@const r = live.rows[i.id]}
      <label class="row" class:on={!i.reason && chosen.has(i.id)} class:off={!!i.reason}>
        <input type="checkbox" disabled={!!i.reason} checked={!i.reason && chosen.has(i.id)} onchange={() => toggle(i.id)} />
        {#if r}<Lamp state={markOf(r)} />{:else}<span class="nolamp"></span>{/if}
        <span class="n">{i.name || i.id}</span>
        {#if i.name && i.name !== i.id}<span class="mono id">{i.id}</span>{/if}
        <span class="end">
          {#if i.reason}<span class="t-small why">{i.reason}</span>{:else if r?.video_codec}<span class="tag">{r.video_codec}</span>{/if}
        </span>
      </label>
    {:else}
      <p class="empty t-small">
        {#if items.length === 0}There are no streams to pick.{:else}No stream matches "{query.trim()}".{/if}
      </p>
    {/each}
  </div>
</div>

<style>
  .pick {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-width: 0;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 14px;
    flex-wrap: wrap;
  }
  .search {
    flex: 1 1 220px;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
    color: var(--ink-3);
  }
  .search:focus-within {
    border-color: var(--accent);
    outline: 2px solid color-mix(in srgb, var(--accent) 25%, transparent);
  }
  .search input {
    flex: 1;
    min-width: 0;
    border: 0;
    outline: 0;
    background: transparent;
    font: inherit;
    padding: 7px 0;
    color: var(--ink);
  }
  .count {
    font-size: var(--t-meta);
    color: var(--ink-2);
    font-variant-numeric: tabular-nums;
  }
  .link {
    all: unset;
    cursor: pointer;
    font-size: var(--t-meta);
    color: var(--accent);
    font-weight: 500;
  }
  .link:hover:not(:disabled) {
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .link:disabled {
    color: var(--ink-3);
    cursor: default;
  }
  .scroll {
    overflow-y: auto;
    border-top: 1px solid var(--line);
  }
  .scroll.more {
    -webkit-mask-image: linear-gradient(to bottom, #000 calc(100% - 36px), transparent);
    mask-image: linear-gradient(to bottom, #000 calc(100% - 36px), transparent);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 8px;
    border-bottom: 1px solid var(--line);
    cursor: pointer;
    min-height: 40px;
  }
  .row:hover:not(.off) {
    background: var(--frame-bg);
  }
  .row.on {
    background: var(--navy-tint);
  }
  .row:has(input:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  .row.off {
    cursor: default;
    color: var(--ink-3);
  }
  .nolamp {
    width: 10px;
  }
  .n {
    font-weight: 600;
    font-size: var(--t-body);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .id {
    color: var(--ink-3);
    font-size: 11.5px;
    white-space: nowrap;
  }
  .end {
    margin-left: auto;
    flex: none;
  }
  .why {
    color: var(--ink-3);
  }
  .empty {
    margin: 0;
    padding: 14px 8px;
    color: var(--ink-3);
  }
</style>
