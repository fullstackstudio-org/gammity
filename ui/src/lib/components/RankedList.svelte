<script lang="ts" module>
  export interface RankRow {
    key: string;
    /** What is shown for the row (a flag may be part of it). */
    label: string;
    /** The size of the row: what the bar and the share are drawn from. */
    value: number;
    /** The number shown at the right. */
    text: string;
    /** A row for "not known" is set in a quieter tone. */
    muted?: boolean;
  }
</script>

<script lang="ts">
  // A short ranked list: a label, a bar relative to the biggest row, the number and the share of
  // the whole. The first rows only; "Show all" hands over to the full table.
  import type { Snippet } from 'svelte';
  import { int } from '../format';

  let {
    title,
    sub,
    rows,
    limit = 5,
    onall,
    children,
  }: {
    title: string;
    /** What the numbers count ("sessions"). */
    sub?: string;
    rows: RankRow[];
    limit?: number;
    /** Opens the full table; the link only shows when there are more rows than `limit`. */
    onall?: () => void;
    /** Under the list (an attribution line). */
    children?: Snippet;
  } = $props();

  const shown = $derived(rows.slice(0, limit));
  const biggest = $derived(Math.max(1, ...rows.map((r) => r.value)));
  const total = $derived(rows.reduce((sum, r) => sum + r.value, 0));
  const share = (v: number) => (total > 0 ? `${Math.round((v / total) * 100)}%` : '');
</script>

<section class="rank" aria-label={title}>
  <h3 class="t-label">{title}{#if sub}<span class="t-meta"> &middot; {sub}</span>{/if}</h3>
  {#if shown.length === 0}
    <p class="none">Nothing in this range.</p>
  {:else}
    <ul>
      {#each shown as r (r.key)}
        <li>
          <span class="name" class:muted={r.muted} title={r.label}>{r.label}</span>
          <span class="bar" aria-hidden="true"><span style="width: {Math.max(2, Math.round((r.value / biggest) * 100))}%"></span></span>
          <span class="n num">{r.text}</span>
          <span class="share num t-meta">{share(r.value)}</span>
        </li>
      {/each}
    </ul>
    {#if rows.length > limit && onall}
      <button type="button" class="all" onclick={onall}>Show all {int(rows.length)}</button>
    {/if}
  {/if}
  {@render children?.()}
</section>

<style>
  .rank {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  h3 {
    margin: 0;
  }
  ul {
    display: flex;
    flex-direction: column;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: grid;
    grid-template-columns: minmax(80px, 1.4fr) minmax(40px, 1fr) auto 38px;
    align-items: center;
    gap: var(--s-3);
    padding: 7px 0;
    border-bottom: 1px solid var(--line);
  }
  li:last-child {
    border-bottom: 0;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .name.muted {
    color: var(--ink-2);
  }
  .bar {
    height: 4px;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--series-1, var(--navy));
  }
  .n {
    text-align: right;
  }
  .share {
    text-align: right;
    color: var(--ink-3);
  }
  .none {
    margin: 0;
    color: var(--ink-2);
  }
  .all {
    all: unset;
    align-self: flex-start;
    cursor: pointer;
    color: var(--navy);
    font-size: var(--t-small);
    font-weight: 500;
  }
  .all:hover {
    text-decoration: underline;
  }
  .all:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
  }
</style>
