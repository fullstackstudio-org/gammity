<script lang="ts" module>
  import type { MarkState } from './StatusMark.svelte';

  export interface StripGroup {
    key: string;
    /** The lower-case word after the count ("online", "failed"). */
    word: string;
    mark: MarkState;
    /** Colour the count in the alarm colour while it is above zero. */
    alarm?: boolean;
  }
  export interface StripItem {
    id: string;
    /** The key of the group the item is in. */
    group: string;
    name: string;
    href: string;
  }
</script>

<script lang="ts">
  // The summary strip above a list, in the look of the Streams status board: the total, the count
  // per state (the counts filter the list) and one lamp per item that opens it. Shown only when
  // the list has items.
  import { int } from '../format';
  import Lamp from './Lamp.svelte';

  let {
    items,
    groups,
    noun,
    plural = `${noun}s`,
    group = 'all',
    ongroup,
    label,
  }: {
    items: StripItem[];
    groups: StripGroup[];
    /** Singular and plural name of what the list holds. */
    noun: string;
    plural?: string;
    /** The group the list is filtered on, or `all`. */
    group?: string;
    ongroup: (next: string) => void;
    /** Accessible name of the strip; defaults to "<Plural> status". */
    label?: string;
  } = $props();

  const counts = $derived(Object.fromEntries(groups.map((g) => [g.key, items.filter((i) => i.group === g.key).length])) as Record<string, number>);
  const byKey = $derived(Object.fromEntries(groups.map((g) => [g.key, g])) as Record<string, StripGroup>);
</script>

<section class="board" aria-label={label ?? `${plural.charAt(0).toUpperCase()}${plural.slice(1)} status`}>
  <span class="total num"><strong>{int(items.length)}</strong> {items.length === 1 ? noun : plural}</span>
  <div class="counts" role="group" aria-label="Filter by state">
    {#each groups as g (g.key)}
      {@const n = counts[g.key]}
      <button type="button" class="count" class:zero={n === 0} class:alarm={g.alarm && n > 0} aria-pressed={group === g.key} disabled={n === 0 && group !== g.key} onclick={() => ongroup(group === g.key ? 'all' : g.key)}>
        <Lamp state={g.mark} size={10} />
        <strong class="num">{int(n)}</strong>
        <span class="w">{g.word}</span>
      </button>
    {/each}
  </div>
  {#if group !== 'all'}<button type="button" class="clear" onclick={() => ongroup('all')}>Show all</button>{/if}
  <div class="lamps" role="group" aria-label="{plural}, one lamp each">
    {#each items as i (i.id)}
      {@const g = byKey[i.group]}
      {#if g}
        <a class="lamp" class:dim={group !== 'all' && group !== i.group} href={i.href} title="{i.name}, {g.word}" aria-label="{i.name}, {g.word}">
          <Lamp state={g.mark} size={12} />
        </a>
      {/if}
    {/each}
  </div>
</section>

<style>
  .board {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-6);
    padding: var(--s-3) var(--s-4);
    background: var(--sunk);
    border-radius: var(--r-panel);
  }
  .total {
    font-size: var(--t-body);
    font-stretch: var(--w-narrow);
    color: var(--ink-2);
  }
  .total strong {
    color: var(--ink);
    font-weight: 600;
  }
  .counts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .count {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-height: 34px;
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
  .count strong {
    font-weight: 600;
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
  .count.alarm strong {
    color: var(--alarm);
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
  .lamps {
    flex: 1 1 260px;
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 2px;
  }
  .lamp {
    display: grid;
    place-items: center;
    padding: 2px;
    border-radius: 4px;
    transition: opacity 120ms ease;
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
</style>
