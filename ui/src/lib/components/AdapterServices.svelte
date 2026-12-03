<script lang="ts">
  // The Services tab of an adapter: the services of the transponder it is tuned to, as rows like
  // the stream list (name and provider, program number, type, access, the stream that reads it and
  // its bit rate), with a search and the Type and Access filters of the scan result. A service no
  // stream reads has a Create stream action. Names and providers come from the broadcast and are
  // shown as received. The bit rate is the one of the stream that reads the service, when it is on
  // air: the adapter itself only measures the whole transponder.
  import type { AdapterDetail, AdapterService } from '../api-types';
  import { serviceTypeLabel, slug, type AdapterUse } from '../adapters';
  import { filterAdapterServices, serviceKind, trackSummary, type ServiceListFilter } from '../adapterservices';
  import { auth } from '../auth.svelte';
  import { bitrate, hex } from '../format';
  import { uniqueId } from '../ids';
  import { live } from '../live.svelte';
  import { openNewStream } from '../prefill';
  import { adapterScanHref, streamHref } from '../router.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';

  let { id, detail, uses, locked }: { id: string; detail: AdapterDetail; uses: AdapterUse[]; locked: boolean } = $props();

  const services = $derived(detail.services.services);

  let query = $state('');
  let kind = $state<ServiceListFilter['kind']>('all');
  let access = $state<ServiceListFilter['access']>('all');

  const shown = $derived(filterAdapterServices(services, { kind, access, query }));
  const filtering = $derived(query.trim() !== '' || kind !== 'all' || access !== 'all');

  // What the counts of a filter describe: the services that pass the search and the other filter.
  const inScope = (k: ServiceListFilter['kind'], a: ServiceListFilter['access']) => filterAdapterServices(services, { kind: k, access: a, query }).length;
  const kindCounts = $derived({ all: inScope('all', access), tv: inScope('tv', access), radio: inScope('radio', access) });
  const accessCounts = $derived({ all: inScope(kind, 'all'), free: inScope(kind, 'free'), scrambled: inScope(kind, 'scrambled') });

  const streamsOfPnr = (pnr: number) => uses.filter((u) => u.pnr === pnr);
  const kindWord = (s: AdapterService) => {
    const k = serviceKind(s);
    return k === 'other' ? serviceTypeLabel(s.service_type) : k === 'tv' ? 'TV' : 'Radio';
  };

  /** The bit rate of the first stream that reads the service and is on air. */
  function rateOf(used: AdapterUse[]): number | null {
    for (const u of used) {
      const row = live.rows[u.stream];
      if (row && row.status === 'onair') return row.bitrate_bps;
    }
    return null;
  }

  /** A free stream id: streams and multiplexes share one namespace. */
  const uniqueStreamId = (base: string) => uniqueId(base === '' ? `${id}-service` : base, [...live.order, ...live.muxes.map((m) => m.id)]);

  /** Opens the new-stream wizard with this service as its source. */
  function createStream(s: AdapterService) {
    openNewStream({
      sources: [{ type: 'dvb', id: 'dvb', adapter: id, pnr: s.pnr }],
      name: s.name ?? `Service ${s.pnr}`,
      id: uniqueStreamId(slug(s.name ?? '') || `${id}-${s.pnr}`),
    });
  }

  function reset() {
    query = '';
    kind = 'all';
    access = 'all';
  }
</script>

<section class="block" aria-label="Services of the transponder">
  <div class="bhead">
    <h2>
      Services on <span class="num">{detail.tune}</span>
      {#if detail.services.transport_stream_id != null || detail.services.original_network_id != null}
        <span class="t-small num ids">
          {#if detail.services.transport_stream_id != null}TSID {detail.services.transport_stream_id}{/if}{#if detail.services.original_network_id != null}, ONID {detail.services.original_network_id}{/if}
        </span>
      {/if}
    </h2>
    {#if auth.canAdmin}<a class="btn small" href={adapterScanHref(id)}><Icon name="search" size={14} /> Scan again</a>{/if}
  </div>

  {#if services.length === 0}
    <EmptyState
      art="adapters"
      title={locked ? 'The tables have not arrived yet.' : 'No services yet.'}
      text={locked ? 'The list fills in within a few seconds.' : 'The list fills in once the adapter has lock and the tables arrived.'}
    />
  {:else}
    <div class="bar">
      <label class="search">
        <Icon name="search" size={16} />
        <span class="sr-only">Search the services</span>
        <input type="search" class="field" bind:value={query} placeholder="Search by name, provider or program number" />
      </label>
      <div class="seg" role="group" aria-label="Type">
        {#each [['all', 'All'], ['tv', 'TV'], ['radio', 'Radio']] as [key, label] (key)}
          <button type="button" aria-pressed={kind === key} onclick={() => (kind = key as ServiceListFilter['kind'])}>
            {label} <span class="n num">{kindCounts[key as 'all' | 'tv' | 'radio']}</span>
          </button>
        {/each}
      </div>
      <div class="seg" role="group" aria-label="Access">
        {#each [['all', 'Any'], ['free', 'Free'], ['scrambled', 'Scrambled']] as [key, label] (key)}
          <button type="button" aria-pressed={access === key} onclick={() => (access = key as ServiceListFilter['access'])}>
            {label} <span class="n num">{accessCounts[key as 'all' | 'free' | 'scrambled']}</span>
          </button>
        {/each}
      </div>
    </div>

    {#if shown.length === 0}
      <p class="t-small none" role="status">
        No service matches{query.trim() !== '' ? ` "${query.trim()}"` : ' these filters'}.
        {#if filtering}<button type="button" class="linkbtn" onclick={reset}>Show all {services.length}</button>{/if}
      </p>
    {:else}
      <table class="rl slim" data-table="services">
        <thead>
          <tr>
            <th>Service</th>
            <th class="c-pnr">Program</th>
            <th class="c-type">Type</th>
            <th class="c-access">Access</th>
            <th>Stream</th>
            <th class="c-rate">Bit rate</th>
            <th class="rl-act"><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each shown as svc (svc.pnr)}
            {@const used = streamsOfPnr(svc.pnr)}
            {@const rate = rateOf(used)}
            <tr data-pnr={svc.pnr}>
              <td class="rl-name-cell">
                <div class="rl-stack">
                  <span class="svc-name">{svc.name ?? `Service ${svc.pnr}`}</span>
                  {#if svc.provider}<span class="rl-meta">{svc.provider}</span>{/if}
                </div>
              </td>
              <td class="num"><span class="lab">Program</span>{svc.pnr}</td>
              <td>
                <div class="rl-stack">
                  <span class="rl-kv">{kindWord(svc)}</span>
                  {#if trackSummary(svc)}<span class="rl-meta num">{trackSummary(svc)}</span>{/if}
                </div>
              </td>
              <td>
                <div class="rl-stack">
                  {#if svc.scrambled}
                    <span class="rl-kv scr"><Icon name="lock" size={14} /> Scrambled</span>
                    {#if svc.ca_system_ids.length > 0}<span class="rl-meta mono">CAID {svc.ca_system_ids.map((c) => hex(c)).join(', ')}</span>{/if}
                  {:else}
                    <span class="rl-kv">Free</span>
                  {/if}
                </div>
              </td>
              <td>
                {#if used.length > 0}
                  <div class="rl-stack">
                    <a class="rl-name" href={streamHref(used[0].stream)}>{used[0].streamName}</a>
                    {#if used.length > 1}<span class="rl-meta">and {used.length - 1} more</span>{/if}
                  </div>
                {:else}
                  <span class="rl-muted">Not used</span>
                {/if}
              </td>
              <td class="num"><span class="lab">Bit rate</span>{#if rate !== null}{bitrate(rate)}{:else}<span class="rl-muted">-</span>{/if}</td>
              <td class="rl-act">
                {#if used.length === 0 && live.canEditConfig}
                  <button type="button" class="btn small" onclick={() => createStream(svc)}>Create stream</button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="t-small">
        {filtering ? `${shown.length} of ${services.length} services. ` : ''}Names and providers come from the broadcast and are shown as received.
      </p>
    {/if}
  {/if}
</section>

<style>
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h2 {
    margin: 0;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .ids {
    font-weight: 400;
    color: var(--ink-2);
  }
  .bhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3) var(--s-4);
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: 1 1 260px;
    max-width: 420px;
    color: var(--ink-2);
  }
  .search input {
    flex: 1;
    min-width: 0;
  }
  .seg .n {
    margin-left: 4px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    color: var(--ink-3);
  }
  .slim {
    min-width: 0;
  }
  .slim th.c-pnr {
    width: 90px;
  }
  .slim th.c-type {
    width: 130px;
  }
  .slim th.c-access {
    width: 170px;
  }
  .slim th.c-rate {
    width: 110px;
  }
  .slim th.rl-act {
    width: 140px;
  }
  .svc-name {
    font-weight: 600;
  }
  .scr {
    color: var(--warn);
    font-weight: 500;
  }
  .none {
    margin: 0;
  }
  .linkbtn {
    border: 0;
    background: transparent;
    font: inherit;
    color: var(--navy);
    cursor: pointer;
    padding: 0;
    margin-left: var(--s-2);
  }
  .linkbtn:hover {
    text-decoration: underline;
  }
  /* The column headers are hidden when a row wraps into a grid: the cells name themselves. */
  .lab {
    display: none;
  }
  @media (max-width: 1180px) {
    .lab {
      display: block;
      margin-bottom: 4px;
      font-size: var(--t-meta);
      color: var(--ink-2);
    }
    .slim :global(tbody tr) {
      grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    }
    .slim :global(td.rl-act) {
      grid-column: 1 / -1;
      grid-row: auto;
      text-align: left;
    }
  }
</style>
