<script lang="ts" module>
  import type { MarkState } from './StatusMark.svelte';

  /** One thing that needs a person: a stream off air, an adapter without lock, a softcam that is down. */
  export interface AttentionItem {
    key: string;
    state: MarkState;
    /** Another word for the state ("Off air" for a stream). */
    word?: string;
    /** What it is, in the operator's words: "Stream", "Adapter", "Softcam", "Multiplex". */
    kind: string;
    name: string;
    /** Why, in words. */
    cause: string;
    /** Since when (Unix ms) when known. */
    sinceMs?: number | null;
    href: string;
    /** The one thing to do: the link text ("Open", "Open adapter"). */
    action: string;
    /** A second action as a button (Restart), only for people who may. */
    extra?: { label: string; run: () => void | Promise<void> };
  }
</script>

<script lang="ts">
  // The Needs attention list of the Overview: one row per problem across object types, each with
  // the cause in words, since when, and what to do. Collapsed after `limit` rows with a link to the
  // rest. Empty: one illustration and one sentence.
  import { clockShort, duration } from '../format';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import StatusMark from './StatusMark.svelte';

  let {
    items,
    now,
    limit = 12,
    emptyTitle = 'Nothing needs attention.',
  }: {
    items: AttentionItem[];
    now: number;
    limit?: number;
    emptyTitle?: string;
  } = $props();

  let all = $state(false);
  const shown = $derived(all ? items : items.slice(0, limit));
  let busy = $state<string | undefined>(undefined);

  async function run(item: AttentionItem) {
    if (!item.extra || busy) return;
    busy = item.key;
    try {
      await item.extra.run();
    } finally {
      busy = undefined;
    }
  }

  function since(ms: number | null | undefined): { text: string; title: string } | null {
    if (!ms) return null;
    const secs = Math.max(0, (now - ms) / 1000);
    return { text: secs < 45 ? 'just now' : duration(secs), title: `Since ${clockShort(ms)}` };
  }
</script>

{#if items.length === 0}
  <EmptyState art="all-clear" title={emptyTitle} />
{:else}
  <ul class="att" aria-label="Needs attention">
    {#each shown as item (item.key)}
      {@const s = since(item.sinceMs)}
      <li class="row" data-state={item.state}>
        <span class="mark"><StatusMark status={item.state} label={item.word} /></span>
        <span class="who">
          <a class="name narrow" href={item.href}>{item.name}</a>
          <span class="kind t-meta">{item.kind}</span>
        </span>
        <span class="cause" title={item.cause}>{item.cause}</span>
        <span class="since num t-small" title={s?.title}>{s ? s.text : ''}</span>
        <span class="acts">
          {#if item.extra}
            <button
              type="button"
              class="btn ghost small icon"
              aria-label="{item.extra.label} {item.name}"
              title="{item.extra.label} {item.name}"
              disabled={busy === item.key}
              onclick={() => void run(item)}
            ><Icon name="restart" size={15} /></button>
          {/if}
          <a class="open" href={item.href} aria-label="{item.action} {item.name}">{item.action}</a>
        </span>
      </li>
    {/each}
  </ul>
  {#if items.length > limit}
    <button type="button" class="more" onclick={() => (all = !all)} aria-expanded={all}>
      {all ? 'Show fewer' : `Show all ${items.length}`}
    </button>
  {/if}
{/if}

<style>
  .att {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .row {
    display: grid;
    grid-template-columns: 6.5rem minmax(9rem, 16rem) minmax(0, 1fr) 4.5rem auto;
    align-items: center;
    gap: var(--s-3);
    min-height: 40px;
    padding: 3px 0;
    border-top: 1px solid var(--line);
  }
  .row:first-child {
    border-top: 0;
  }
  .who {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
    min-width: 0;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
    text-decoration: none;
    color: var(--ink);
  }
  .name:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .kind {
    flex-shrink: 0;
  }
  .cause {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink-2);
  }
  .since {
    text-align: right;
    white-space: nowrap;
  }
  .acts {
    display: inline-flex;
    gap: var(--s-1);
    justify-content: flex-end;
  }
  .acts {
    align-items: center;
  }
  .open {
    min-width: 5.5rem;
    padding: 4px var(--s-2);
    border-radius: var(--r-control);
    color: var(--navy);
    font-weight: 500;
    text-align: right;
    text-decoration: none;
  }
  .open:hover {
    background: var(--navy-tint);
  }
  .more {
    all: unset;
    cursor: pointer;
    margin-top: var(--s-2);
    color: var(--navy);
    font-weight: 500;
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .more:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }
  @media (max-width: 900px) {
    .row {
      grid-template-columns: auto minmax(0, 1fr) auto;
      grid-template-areas:
        'mark who since'
        'cause cause acts';
      row-gap: 2px;
      padding: var(--s-2) 0;
    }
    .mark {
      grid-area: mark;
    }
    .who {
      grid-area: who;
    }
    .since {
      grid-area: since;
    }
    .cause {
      grid-area: cause;
      white-space: normal;
    }
    .acts {
      grid-area: acts;
    }
  }
</style>
