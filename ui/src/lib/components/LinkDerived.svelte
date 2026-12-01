<script lang="ts">
  // The parts of a stream that come over the gammity link, read-only and marked "from link": the
  // whole stream when a mirror rule derived it, or the guide, preview, archive and name a stream
  // takes over from the upstream of its input. They are not in the config file; to change them,
  // change the rule or the input's settings. What the upstream does not share is named too.
  import { onMount } from 'svelte';
  import type { DerivedPartInfo, StreamRow } from '../api-types';
  import { live } from '../live.svelte';
  import { notShared, notSharedText } from '../link';

  let { row }: { row: StreamRow } = $props();

  const KIND: Record<string, string> = { output: 'Output', epg: 'Guide', dvr: 'Archive', meta: 'Name and details' };
  const parts = $derived<DerivedPartInfo[]>(row.derived ?? []);

  onMount(() => {
    live.watchLink();
    return () => live.unwatchLink();
  });

  /** What the upstreams of this stream's inputs do not share (preview, guide, catch-up). */
  const missing = $derived.by(() => {
    const inputs = (live.link?.inputs ?? []).filter((i) => i.stream === row.id);
    const found = new Set<string>();
    for (const i of inputs) {
      const up = live.link?.upstreams?.find((u) => u.id === i.provider);
      const summary = up?.streams.find((s) => s.id === i.upstream_stream)?.summary;
      for (const m of notShared(summary)) found.add(m);
    }
    return [...found];
  });
  const missingText = $derived(notSharedText(missing));
</script>

{#if row.origin}
  <div class="derived" role="note" data-derived="stream">
    <p>
      <span class="tag kind from">from link</span>
      Derived by {row.origin.reason}{row.origin.providers?.length ? `, from ${row.origin.providers.join(', ')}` : ''}. This stream is not in the config file and is read-only here: change the rule, or add a stream with the same id to override it.
    </p>
    {#if missingText}<p class="t-meta">{missingText}.</p>{/if}
  </div>
{:else if parts.length > 0}
  <div class="derived" role="note" data-derived="parts">
    <p>Taken over from the gammity link. Read-only and not in the config file; change the settings of the input to change them.</p>
    <ul>
      {#each parts as p (`${p.kind}:${p.id}`)}
        <li data-derived-part="{p.kind}:{p.id}">
          <span class="tag kind from">from link</span>
          <b>{KIND[p.kind] ?? p.kind}</b>
          {#if p.kind === 'output' || p.kind === 'meta'}<span class="mono t-meta">{p.id}</span>{/if}
          <span class="t-meta">{p.origin.reason}{p.origin.providers?.length ? `, from ${p.origin.providers.join(', ')}` : ''}</span>
        </li>
      {/each}
    </ul>
    {#if missingText}<p class="t-meta" data-not-shared>{missingText}.</p>{/if}
  </div>
{/if}

<style>
  .derived {
    padding: var(--s-3) var(--s-4);
    border-radius: var(--r-panel);
    background: var(--sunk);
    font-size: var(--t-meta);
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  p {
    margin: 0;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  li {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .from {
    background: var(--navy-tint);
    color: var(--navy);
  }
</style>
