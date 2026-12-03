<script lang="ts">
  // The summary strip of the Transcoded streams list, like the status board of the Streams list:
  // the count of all, the counts per state group (they filter the list) and one lamp per
  // transcoded stream that opens it.
  import { int } from '../../format';
  import { STATE_GROUPS, stateGroup, type StateGroup } from '../../transcode/overview';
  import Lamp from '../Lamp.svelte';
  import type { MarkState } from '../StatusMark.svelte';

  type Item = { id: string; state: string; name: string; href: string };

  let {
    items,
    group = 'all',
    ongroup,
  }: {
    items: Item[];
    group?: StateGroup | 'all';
    ongroup: (next: StateGroup | 'all') => void;
  } = $props();

  const words: Record<StateGroup, string> = { running: 'running', starting: 'starting', failed: 'failed', idle: 'idle' };
  const marks: Record<StateGroup, MarkState> = { running: 'onair', starting: 'starting', failed: 'error', idle: 'idle' };
  const counts = $derived(
    Object.fromEntries(STATE_GROUPS.map((g) => [g, items.filter((i) => stateGroup(i.state) === g).length])) as Record<StateGroup, number>,
  );
</script>

<section class="board" aria-label="Transcoded streams status">
  <span class="total num"><strong>{int(items.length)}</strong> transcoded {items.length === 1 ? 'stream' : 'streams'}</span>
  <div class="counts" role="group" aria-label="Filter by state">
    {#each STATE_GROUPS as g (g)}
      {@const n = counts[g]}
      <button type="button" class="count k-{g}" class:zero={n === 0} aria-pressed={group === g} disabled={n === 0 && group !== g} onclick={() => ongroup(group === g ? 'all' : g)}>
        <Lamp state={marks[g]} size={10} />
        <strong class="num">{int(n)}</strong>
        <span class="w">{words[g]}</span>
      </button>
    {/each}
  </div>
  {#if group !== 'all'}<button type="button" class="clear" onclick={() => ongroup('all')}>Show all</button>{/if}
  <div class="lamps" role="group" aria-label="Transcoded streams, one lamp each">
    {#each items as i (i.id)}
      {@const g = stateGroup(i.state)}
      <a class="lamp" class:dim={group !== 'all' && group !== g} href={i.href} title="{i.name}, {words[g]}" aria-label="{i.name}, {words[g]}">
        <Lamp state={marks[g]} size={12} />
      </a>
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
  .count.k-failed:not(.zero) strong {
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
