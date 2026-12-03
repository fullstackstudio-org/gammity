<script lang="ts">
  // "Another stream" as the source of an input: a stream of this server (searchable, with its
  // state, codec and bit rate; the stream itself and streams that would make a loop are not
  // offered) or a stream of another server of the cluster or a link upstream (the same listing as
  // "External gammity", which makes a `gammity` input). It returns the config of one input and
  // writes nothing: the caller puts it in its draft.
  import { untrack } from 'svelte';
  import { bitrate } from '../format';
  import { live } from '../live.svelte';
  import { typeBase, uniqueId } from '../ids';
  import type { InputConfig } from '../prefill';
  import { streamChoices, streamInputConfig } from '../streamloop';
  import SourcePicker from './SourcePicker.svelte';
  import StatusMark from './StatusMark.svelte';

  type Where = 'local' | 'remote';

  let {
    value = $bindable(null),
    takenIds = [],
    selfId,
  }: {
    /** The chosen input, or null while nothing is chosen. */
    value?: InputConfig | null;
    /** Input ids already used in the stream, so the new input gets a free one. */
    takenIds?: string[];
    /** The stream the input is for: it is not offered, and neither is a stream that reads it. */
    selfId: string;
  } = $props();

  const uid = $props.id();
  const LIMIT = 100;
  let where = $state<Where>('local');
  let query = $state('');
  let tab = $state<'gammity'>('gammity');

  const found = $derived(streamChoices(live.streams, live.streamConfig, selfId, query));
  const chosen = $derived(value?.type === 'stream' ? String((value as Record<string, unknown>).stream ?? '') : '');

  function setWhere(w: Where) {
    if (w === where) return;
    where = w;
    value = null;
  }

  /** The id of a new input: `stream-<id>` (numbered when taken), cut to what an id may hold. */
  const inputId = (stream: string) => uniqueId(typeBase(`stream-${stream}`), takenIds);

  function choose(id: string) {
    value = streamInputConfig(id, untrack(() => inputId(id))) as InputConfig;
  }
</script>

<div class="sp">
  <div class="seg" role="tablist" aria-label="Where the stream runs">
    <button type="button" role="tab" aria-selected={where === 'local'} onclick={() => setWhere('local')}>On this server</button>
    <button type="button" role="tab" aria-selected={where === 'remote'} onclick={() => setWhere('remote')}>In the cluster and other servers</button>
  </div>

  {#if where === 'local'}
    <div class="tools">
      <input class="field compact grow" type="search" placeholder="Search name or id" aria-label="Search streams" bind:value={query} />
    </div>
    <div class="list" role="group" aria-label="Streams of this server">
      {#each found.choices.slice(0, LIMIT) as c (c.id)}
        <button type="button" class="row" class:on={chosen === c.id} aria-pressed={chosen === c.id} onclick={() => choose(c.id)}>
          <span class="name"><StatusMark status={c.status as 'onair'} word={false} /> {c.name}</span>
          <span class="meta mono">{c.id}</span>
          <span class="used t-meta">{[c.codec, c.bitrate_bps > 0 ? bitrate(c.bitrate_bps) : null].filter(Boolean).join(' · ')}</span>
        </button>
      {:else}
        <p class="t-meta pad">{query.trim() === '' ? 'This server has no other stream to take.' : 'No stream matches.'}</p>
      {/each}
      {#if found.choices.length > LIMIT}<p class="t-meta pad">Showing {LIMIT} of {found.choices.length}. Search to narrow it down.</p>{/if}
    </div>
    {#if found.looping > 0}
      <p class="t-meta" id="{uid}-loop">{found.looping === 1 ? 'One stream is not listed: it' : `${found.looping} streams are not listed: they`} already take{found.looping === 1 ? 's' : ''} this stream as input, which would make a loop.</p>
    {/if}
  {:else}
    <SourcePicker bind:value bind:tab {takenIds} fixed />
  {/if}
</div>

<style>
  .sp {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    min-width: 0;
  }
  .seg {
    align-self: flex-start;
    max-width: 100%;
    overflow-x: auto;
  }
  .tools {
    display: flex;
    gap: var(--s-2);
    align-items: center;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .list {
    display: flex;
    flex-direction: column;
    max-height: 340px;
    overflow-y: auto;
    border: 1px solid var(--line);
    border-radius: var(--r-control);
  }
  .row {
    all: unset;
    box-sizing: border-box;
    display: grid;
    grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--s-3);
    align-items: center;
    padding: 9px var(--s-3);
    border-bottom: 1px solid var(--line);
    cursor: pointer;
  }
  .row:last-child {
    border-bottom: 0;
  }
  .row:hover {
    background: var(--sunk);
  }
  .row.on {
    background: var(--navy-tint);
    box-shadow: inset 3px 0 0 var(--navy);
  }
  .row:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .name {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 500;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .meta,
  .used {
    color: var(--ink-2);
    font-size: var(--t-meta);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pad {
    margin: 0;
    padding: var(--s-3);
  }
  @media (max-width: 640px) {
    .row {
      grid-template-columns: minmax(0, 1fr);
      gap: 2px;
    }
  }
</style>
