<script lang="ts">
  // Step 3 of the scan wizard: pick the services to make streams of. The transponders of the result
  // are a sortable list; one is open at a time (the adapter receives one transponder, so a stream set
  // is made from one). The search at the top looks through every transponder. What an adapter already
  // receives and what is already a stream is shown, so nothing is added twice. Names and providers
  // come from the air and are shown as text.
  import { tick } from 'svelte';
  import type { AdapterScan } from '../../api-types';
  import { serviceTypeLabel } from '../../adapters';
  import { dateTime, hex } from '../../format';
  import { live } from '../../live.svelte';
  import { adapterHref, streamHref } from '../../router.svelte';
  import { kindOf, type ServiceFilter } from '../../scan';
  import {
    allHits,
    csvName,
    holdersOf,
    searchAll,
    sortTransponders,
    systemName,
    transponderRows,
    type Hit,
    type StreamFact,
    type TransponderRow,
    type TransponderSort,
  } from '../../scanresult';
  import Icon from '../Icon.svelte';
  import ScanExport from './ScanExport.svelte';

  let {
    scan,
    transponder = $bindable(),
    selected = $bindable(),
    readonly = false,
    savedAt = null,
    onback,
    onnext,
    onrescan,
  }: {
    scan: AdapterScan;
    /** Index in `scan.transponders`. */
    transponder: number;
    selected: Set<number>;
    /** Browse and export only: no choosing of services. */
    readonly?: boolean;
    /** The result is a saved one, from this time (milliseconds since the Unix epoch). */
    savedAt?: number | null;
    onback: () => void;
    onnext: () => void;
    onrescan?: () => void;
  } = $props();

  let query = $state('');
  let kind = $state<ServiceFilter['kind']>('all');
  let access = $state<ServiceFilter['access']>('all');
  let use = $state<'all' | 'new'>('all');
  let sortKey = $state<TransponderSort>('frequency');
  let desc = $state(false);
  /** The service the search led to: marked in the table of its transponder. */
  let highlight = $state<number | null>(null);
  let host = $state<HTMLElement | undefined>();

  const rows = $derived(transponderRows(scan, live.adapters, live.streamConfig as unknown as Record<string, StreamFact>));
  const sorted = $derived(sortTransponders(rows, sortKey, desc));
  const row = $derived<TransponderRow | undefined>(rows.find((r) => r.index === transponder));
  const empty = $derived(scan.transponders.filter((t) => t.services.length === 0));
  const why = (t: AdapterScan['transponders'][number]) => t.error ?? (t.locked ? 'No services found' : 'No lock');

  const searching = $derived(query.trim() !== '');
  const inStream = (r: TransponderRow, pnr: number) => r.inStreams.has(pnr);
  const keepUse = (h: Hit) => use === 'all' || !inStream(h.row, h.service.pnr);

  /** Every service of the result that passes the search and the filters, on any transponder. */
  const matches = $derived(searchAll(rows, query, { kind, access }).filter(keepUse));
  const filtering = $derived(searching || kind !== 'all' || access !== 'all' || use !== 'all');

  /** The services of the open transponder that pass the filters. */
  const shown = $derived((row?.t.services ?? []).filter((s) => kind === 'all' || kindOf(s) === kind).filter((s) => access === 'all' || (access === 'free' ? !s.scrambled : s.scrambled)).filter((s) => use === 'all' || !row?.inStreams.has(s.pnr)));
  const pickable = $derived(shown.filter((s) => !row?.inStreams.has(s.pnr)));
  const allPickableSelected = $derived(pickable.length > 0 && pickable.every((s) => selected.has(s.pnr)));

  /** What the counts of the filters describe: the matches of the search, or the open transponder. */
  const scope = $derived(searching ? searchAll(rows, query, { kind: 'all', access: 'all' }).map((h) => h.service) : (row?.t.services ?? []));
  const kinds = $derived({
    all: scope.length,
    tv: scope.filter((s) => kindOf(s) === 'tv').length,
    radio: scope.filter((s) => kindOf(s) === 'radio').length,
  });
  const accessCounts = $derived({
    all: scope.length,
    free: scope.filter((s) => !s.scrambled).length,
    scrambled: scope.filter((s) => s.scrambled).length,
  });

  const csvAll = $derived(allHits(rows));
  const file = $derived(csvName(scan.adapter, savedAt ?? scan.finished_ms ?? scan.started_ms));

  function open(index: number, pnr: number | null = null) {
    if (index !== transponder) {
      transponder = index;
      selected = new Set();
    }
    highlight = pnr;
    if (pnr !== null) {
      query = '';
      void tick().then(() => host?.querySelector(`[data-pnr="${pnr}"]`)?.scrollIntoView({ block: 'center' }));
    }
  }

  function toggle(pnr: number) {
    const next = new Set(selected);
    if (next.has(pnr)) next.delete(pnr);
    else next.add(pnr);
    selected = next;
  }

  function toggleShown() {
    const next = new Set(selected);
    if (allPickableSelected) for (const s of pickable) next.delete(s.pnr);
    else for (const s of pickable) next.add(s.pnr);
    selected = next;
  }

  function sortBy(key: TransponderSort) {
    if (sortKey === key) desc = !desc;
    else {
      sortKey = key;
      desc = false;
    }
  }
  const ariaSort = (key: TransponderSort) => (sortKey === key ? (desc ? 'descending' : 'ascending') : 'none');
  const holderAdapters = (summary: string) => holdersOf(summary, live.adapters).filter((id) => id !== scan.adapter);
  const counts = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
</script>

<section class="panel" aria-labelledby="select-h" bind:this={host}>
  <div class="panel-head" id="select-h">
    Choose the services
    <span class="sp"></span>
    <ScanExport all={csvAll} filtered={filtering ? matches : null} {file} />
  </div>
  <div class="body">
    {#if savedAt !== null}
      <div class="saved" role="note">
        <Icon name="info" size={15} />
        <span>
          Saved result from {dateTime(savedAt)}. Streams are made from it as it was then; scan again for what the air holds now.
        </span>
        {#if onrescan}<button type="button" class="btn small" onclick={onrescan}>Scan again</button>{/if}
      </div>
    {/if}

    <label class="search">
      <Icon name="search" size={16} />
      <span class="sr-only">Search all transponders</span>
      <input
        type="search"
        class="field"
        bind:value={query}
        placeholder={sorted.length > 1 ? 'Search every transponder by name, provider, service id or LCN' : 'Search by name, provider, service id or LCN'}
      />
    </label>

    <div class="bar">
      <div class="seg" role="group" aria-label="Type">
        {#each [['all', 'All'], ['tv', 'TV'], ['radio', 'Radio']] as [key, label] (key)}
          <button type="button" aria-pressed={kind === key} onclick={() => (kind = key as ServiceFilter['kind'])}>
            {label} <span class="n num">{kinds[key as 'all' | 'tv' | 'radio']}</span>
          </button>
        {/each}
      </div>
      <div class="seg" role="group" aria-label="Access">
        {#each [['all', 'Any'], ['free', 'Free'], ['scrambled', 'Scrambled']] as [key, label] (key)}
          <button type="button" aria-pressed={access === key} onclick={() => (access = key as ServiceFilter['access'])}>
            {label} <span class="n num">{accessCounts[key as 'all' | 'free' | 'scrambled']}</span>
          </button>
        {/each}
      </div>
      <div class="seg" role="group" aria-label="Streams">
        {#each [['all', 'Every service'], ['new', 'Not in a stream yet']] as [key, label] (key)}
          <button type="button" aria-pressed={use === key} onclick={() => (use = key as 'all' | 'new')}>{label}</button>
        {/each}
      </div>
    </div>

    {#if searching}
      <div class="scroll">
        <table class="tbl" data-table="scan-search">
          <thead>
            <tr>
              <th>Name</th>
              <th class="r">Service id</th>
              <th class="r">LCN</th>
              <th>Provider</th>
              <th>Transponder</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {#each matches as h (`${h.row.index}:${h.service.pnr}`)}
              <tr class="go" onclick={() => open(h.row.index, h.service.pnr)}>
                <td class="svc-name">
                  <button type="button" class="link" onclick={(e) => (e.stopPropagation(), open(h.row.index, h.service.pnr))}>
                    {h.service.name ?? `Service ${h.service.pnr}`}
                  </button>
                </td>
                <td class="r num">{h.service.pnr}</td>
                <td class="r num">{h.service.lcn ?? '-'}</td>
                <td>{h.service.provider ?? '-'}</td>
                <td class="num">{h.row.label}</td>
                <td class="t-small">
                  {#if h.row.inStreams.has(h.service.pnr)}In stream {h.row.inStreams.get(h.service.pnr)}
                  {:else if h.row.tunedOn.length > 0}On adapter {h.row.tunedOn.join(', ')}
                  {:else}Free{/if}
                </td>
              </tr>
            {:else}
              <tr><td colspan="6" class="empty">No service matches “{query.trim()}”.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="t-small note" aria-live="polite">
        {counts(matches.length, 'service', 'services')} on {counts(new Set(matches.map((m) => m.row.index)).size, 'transponder', 'transponders')}. Pick one to open its transponder.
      </p>
    {:else}
      {#if sorted.length > 1}
        <div class="scroll tps">
          <table class="tbl" data-table="scan-transponders">
            <thead>
              <tr>
                <th aria-sort={ariaSort('frequency')}>
                  <button type="button" class="sort" onclick={() => sortBy('frequency')}>
                    Transponder {#if sortKey === 'frequency'}<Icon name={desc ? 'chevron-up' : 'chevron-down'} size={12} />{/if}
                  </button>
                </th>
                <th>System</th>
                <th class="r" aria-sort={ariaSort('services')}>
                  <button type="button" class="sort" onclick={() => sortBy('services')}>
                    Services {#if sortKey === 'services'}<Icon name={desc ? 'chevron-up' : 'chevron-down'} size={12} />{/if}
                  </button>
                </th>
                <th class="r" aria-sort={ariaSort('free')}>
                  <button type="button" class="sort" onclick={() => sortBy('free')}>
                    Free / scrambled {#if sortKey === 'free'}<Icon name={desc ? 'chevron-up' : 'chevron-down'} size={12} />{/if}
                  </button>
                </th>
                <th aria-sort={ariaSort('status')}>
                  <button type="button" class="sort" onclick={() => sortBy('status')}>
                    Status {#if sortKey === 'status'}<Icon name={desc ? 'chevron-up' : 'chevron-down'} size={12} />{/if}
                  </button>
                </th>
              </tr>
            </thead>
            <tbody>
              {#each sorted as r (r.index)}
                <tr class="go" class:on={r.index === transponder} onclick={() => open(r.index)}>
                  <td class="num">
                    <button type="button" class="link tp" aria-pressed={r.index === transponder} onclick={(e) => (e.stopPropagation(), open(r.index))}>
                      {r.label}
                    </button>
                  </td>
                  <td class="t-small">{systemName(String((r.t.tune as { system?: string }).system ?? ''))}</td>
                  <td class="r t-small num">{r.services} <span class="dim">({r.tv} TV, {r.radio} radio)</span></td>
                  <td class="r t-small num">{r.free} / {r.scrambled}</td>
                  <td class="t-small">
                    {#if r.own}<span class="own">Tuned on {scan.adapter}</span>{#if r.holders.length > 0}, {r.holders.join(', ')}{/if}
                    {:else if r.holders.length > 0}<span class="own">Tuned on
                        {#each r.holders as h, i (h)}{i > 0 ? ', ' : ''}<a href={adapterHref(h)} onclick={(e) => e.stopPropagation()}>{h}</a>{/each}</span>
                    {:else}<span class="dim">Free</span>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if row}
        <div class="summary">
          <div class="who">
            <strong class="num">{row.label}</strong>
            <span class="t-small">
              {systemName(String((row.t.tune as { system?: string }).system ?? ''))}{row.t.network_name ? `, network ${row.t.network_name}` : ''}
              · {counts(row.services, 'service', 'services')}
            </span>
          </div>
          {#if !readonly}
            <span class="t-small num" aria-live="polite">{selected.size} of {row.services} selected</span>
          {/if}
        </div>
        {#if !readonly && !row.own}
          <div class="info" role="note">
            <Icon name="warn" size={15} />
            This transponder is not the one the adapter is tuned to. Creating streams from it also retunes the adapter; you confirm that on the last step.
          </div>
        {/if}

        <div class="scroll svc">
          <table class="tbl" data-table="scan-services">
            <thead>
              <tr>
                {#if !readonly}
                  <th class="chk">
                    <input type="checkbox" aria-label="Select all services shown" checked={allPickableSelected} disabled={pickable.length === 0} onchange={toggleShown} />
                  </th>
                {/if}
                <th>Name</th>
                <th class="r">Service id</th>
                <th class="r">LCN</th>
                <th>Type</th>
                <th>Provider</th>
                <th>Access</th>
                <th>Tracks</th>
                <th>Streams</th>
              </tr>
            </thead>
            <tbody>
              {#each shown as s (s.pnr)}
                <tr class:picked={selected.has(s.pnr)} class:hit={highlight === s.pnr} data-pnr={s.pnr}>
                  {#if !readonly}
                    <td class="chk">
                      <input type="checkbox" aria-label="Select {s.name ?? `service ${s.pnr}`}" checked={selected.has(s.pnr)} onchange={() => toggle(s.pnr)} />
                    </td>
                  {/if}
                  <td class="svc-name">{s.name ?? `Service ${s.pnr}`}</td>
                  <td class="r num">{s.pnr}</td>
                  <td class="r num">{s.lcn ?? '-'}</td>
                  <td>{serviceTypeLabel(s.service_type)}</td>
                  <td>{s.provider ?? '-'}</td>
                  <td>
                    {#if s.scrambled}
                      <span class="scr"><Icon name="lock" size={13} /> Scrambled</span>
                      {#if s.ca_system_ids.length > 0}<div class="t-small mono">CAID {s.ca_system_ids.map((c) => hex(c)).join(', ')}</div>{/if}
                    {:else}
                      <span class="t-small">Free</span>
                    {/if}
                  </td>
                  <td class="t-small num">{s.video} video, {s.audio} audio</td>
                  <td>
                    {#if row.inStreams.has(s.pnr)}
                      <span class="t-small">In stream <a href={streamHref(row.inStreams.get(s.pnr) ?? '')}>{row.inStreams.get(s.pnr)}</a></span>
                    {:else}
                      <span class="t-small dim">Not used</span>
                    {/if}
                  </td>
                </tr>
              {:else}
                <tr>
                  <td colspan={readonly ? 8 : 9} class="empty">
                    {row.services === 0 ? 'No services on this transponder.' : 'No services match these filters.'}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="t-small note">No transponder of this scan has services.</p>
      {/if}
    {/if}

    {#if empty.length > 0}
      <details class="nit">
        <summary>{counts(empty.length, 'transponder', 'transponders')} of the network without services</summary>
        <table class="tbl" data-table="scan-empty">
          <tbody>
            {#each empty as t (t.summary)}
              <tr>
                <td class="num">{t.summary}</td>
                <td class="t-small">{why(t)}</td>
                <td class="t-small">
                  {#if t.configured}Tuned on {scan.adapter}
                  {:else if holderAdapters(t.summary).length > 0}Tuned on
                    {#each holderAdapters(t.summary) as h, i (h)}{i > 0 ? ', ' : ''}<a href={adapterHref(h)}>{h}</a>{/each}
                  {:else}Free{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </details>
    {/if}

    <div class="foot">
      <button type="button" class="btn" onclick={onback}>Back</button>
      <span class="sp"></span>
      {#if readonly}
        {#if onrescan}<button type="button" class="btn primary" onclick={onrescan}>Scan again</button>{/if}
      {:else}
        <button type="button" class="btn primary" disabled={selected.size === 0} onclick={onnext}>Choose outputs</button>
      {/if}
    </div>
  </div>
</section>

<style>
  .body {
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .sp {
    flex: 1;
  }
  .note {
    margin: 0;
  }
  .dim {
    color: var(--ink-3);
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--muted);
  }
  .search input {
    flex: 1;
    min-width: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 16px;
  }
  .seg .n {
    margin-left: 4px;
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    color: var(--ink-3);
  }
  .saved {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 9px 12px;
    background: var(--frame-bg);
    border-radius: var(--r-control);
    font-size: var(--t-body);
  }
  .saved span {
    flex: 1;
  }
  .scroll {
    overflow: auto;
    border-radius: var(--r-control);
  }
  .tps {
    max-height: 300px;
  }
  .svc {
    max-height: 520px;
  }
  .sort {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    border: 0;
    background: transparent;
    font: inherit;
    color: inherit;
    cursor: pointer;
    padding: 0;
  }
  .link {
    border: 0;
    background: transparent;
    font: inherit;
    color: var(--navy);
    cursor: pointer;
    padding: 0;
    text-align: left;
  }
  .go {
    cursor: pointer;
  }
  .go.on td {
    background: var(--navy-tint);
  }
  .go.on .tp {
    font-weight: 600;
  }
  .own {
    color: var(--onair);
  }
  .summary {
    position: sticky;
    top: 0;
    z-index: 3;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 0;
    background: var(--paper);
    border-bottom: 1px solid var(--line);
  }
  .who {
    display: flex;
    flex-direction: column;
  }
  .info {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 9px 12px;
    background: var(--warn-tint);
    border-radius: var(--r-control);
    font-size: var(--t-body);
  }
  .nit summary {
    cursor: pointer;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .nit table {
    margin-top: var(--s-2);
  }
  .chk {
    width: 36px;
    text-align: center;
  }
  .picked td {
    background: var(--navy-tint);
  }
  .hit td {
    background: var(--warn-tint);
  }
  .svc-name {
    font-weight: 500;
  }
  .scr {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--warn);
    font-weight: 500;
  }
  .empty {
    padding: 28px 16px;
    text-align: center;
    color: var(--muted);
  }
  .foot {
    position: sticky;
    bottom: 0;
    z-index: 3;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 0 2px;
    background: var(--paper);
    border-top: 1px solid var(--line);
  }
</style>
