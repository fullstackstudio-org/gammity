<script lang="ts">
  // The live side of a `gammity` input, in its drawer: whether the pull runs and why not, which
  // upstream it comes from (and through which servers), how the other upstreams stand, and what
  // the upstream says about the stream: its service, tracks, timing and what it does not share.
  import { onMount } from 'svelte';
  import { bitrate, int } from '../format';
  import { hintsText, inputMark, notShared, notSharedText, providerWord, serviceText } from '../link';
  import { live } from '../live.svelte';
  import StatusMark from './StatusMark.svelte';

  let { stream, input }: { stream: string; input: string } = $props();

  onMount(() => {
    live.watchLink();
    return () => live.unwatchLink();
  });

  const view = $derived(live.link?.inputs?.find((i) => i.stream === stream && i.input === input));
  const upstream = $derived(live.link?.upstreams?.find((u) => u.id === view?.provider));
  const known = $derived(upstream?.streams.find((s) => s.id === view?.upstream_stream));
  const summary = $derived(known?.summary ?? null);
  const mark = $derived(view ? inputMark(view.state) : null);
  const service = $derived(serviceText(summary?.service));
  const hints = $derived(summary ? hintsText(summary.hints, summary.on_demand) : null);
  const missing = $derived(notSharedText(notShared(summary)));
</script>

<section class="lip sunk" aria-label="Link status of input {input}" data-link-input={input}>
  {#if !view}
    <p class="t-meta">The pull from the other server shows here once the stream runs.</p>
  {:else if mark}
    <div class="line">
      <StatusMark status={mark.mark} label={mark.label} />
      {#if view.state === 'running'}<span class="num t-meta">{bitrate(view.bitrate_bps ?? 0)}</span>{/if}
      {#if view.cluster_hop}<span class="tag">cluster node</span>{/if}
    </div>
    {#if view.reason && view.state !== 'running'}<p class="why" data-reason>{view.reason}</p>{/if}
    <dl>
      <div><dt>Pulling from</dt><dd class="mono">{view.provider ?? 'nobody yet'}</dd></div>
      {#if view.via.length > 1}<div><dt>Through</dt><dd class="mono">{view.via.join(', ')}</dd></div>{/if}
      {#if known?.name}<div><dt>Name there</dt><dd>{known.name}</dd></div>{/if}
      {#if service}<div><dt>Service</dt><dd>{service}</dd></div>{/if}
      {#if hints}<div><dt>Upstream</dt><dd data-hints>{hints}</dd></div>{/if}
      {#if view.reconnects > 0}<div><dt>Restarts</dt><dd class="num">{int(view.reconnects)}</dd></div>{/if}
    </dl>
    {#if view.providers.length > 1}
      <ul class="prov">
        {#each view.providers as p (p.id)}
          <li><span class="mono">{p.id}</span> <span class="t-meta">{providerWord(p.state)}{p.error ? `: ${p.error}` : ''}</span></li>
        {/each}
      </ul>
    {/if}
    {#if missing}<p class="t-meta" data-not-shared>{missing}.</p>{/if}
  {/if}
  <p class="t-small"><a href="#/cluster/link">Peers, upstreams and mirror rules</a></p>
</section>

<style>
  .lip {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    padding: var(--s-3) var(--s-4);
    font-size: var(--t-meta);
  }
  p {
    margin: 0;
  }
  .line {
    display: flex;
    align-items: center;
    gap: var(--s-3);
  }
  .why {
    color: var(--alarm);
    overflow-wrap: anywhere;
  }
  dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 2px var(--s-4);
    margin: 0;
  }
  dl > div {
    display: contents;
  }
  dt {
    color: var(--ink-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .prov {
    margin: 0;
    padding: 0;
    list-style: none;
  }
</style>
