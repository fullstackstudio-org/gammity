<script lang="ts">
  // Step 3 of the scan wizard: pick the services to make streams of. A stream set is made from one
  // transponder at a time (the adapter can only be tuned to one), so choosing another transponder
  // starts a new selection. Names and providers come from the air and are shown as text.
  import type { AdapterScan, ScanServiceInfo } from '../../api-types';
  import { serviceTypeLabel, systemLabel } from '../../adapters';
  import { hex } from '../../format';
  import { filterServices, kindOf, type ServiceFilter } from '../../scan';
  import Icon from '../Icon.svelte';

  let {
    scan,
    transponder = $bindable(),
    selected = $bindable(),
    taken,
    onback,
    onnext,
  }: {
    scan: AdapterScan;
    /** Index in `scan.transponders`. */
    transponder: number;
    selected: Set<number>;
    /** Program numbers that streams already read from this adapter, by pnr. */
    taken: Map<number, string>;
    onback: () => void;
    onnext: () => void;
  } = $props();

  let filter = $state<ServiceFilter>({ kind: 'all', access: 'all', query: '' });

  const withServices = $derived(scan.transponders.map((t, i) => ({ t, i })).filter((x) => x.t.services.length > 0));
  const current = $derived(scan.transponders[transponder]);
  const all = $derived<ScanServiceInfo[]>(current?.services ?? []);
  const shown = $derived(filterServices(all, filter));
  const allShownSelected = $derived(shown.length > 0 && shown.every((s) => selected.has(s.pnr)));

  const kinds = $derived({
    all: all.length,
    tv: all.filter((s) => kindOf(s) === 'tv').length,
    radio: all.filter((s) => kindOf(s) === 'radio').length,
  });
  const accessCounts = $derived({
    all: all.length,
    free: all.filter((s) => !s.scrambled).length,
    scrambled: all.filter((s) => s.scrambled).length,
  });

  function pick(i: number) {
    if (i === transponder) return;
    transponder = i;
    selected = new Set();
  }

  function toggle(pnr: number) {
    const next = new Set(selected);
    if (next.has(pnr)) next.delete(pnr);
    else next.add(pnr);
    selected = next;
  }

  function toggleShown() {
    const next = new Set(selected);
    if (allShownSelected) for (const s of shown) next.delete(s.pnr);
    else for (const s of shown) next.add(s.pnr);
    selected = next;
  }
</script>

<section class="panel" aria-labelledby="select-h">
  <div class="panel-head" id="select-h">Choose the services</div>
  <div class="body">
    {#if withServices.length > 1}
      <div class="tps" role="radiogroup" aria-label="Transponder">
        {#each withServices as { t, i } (i)}
          <label class="tp" class:on={i === transponder}>
            <input type="radio" name="tp" checked={i === transponder} onchange={() => pick(i)} />
            <span>
              <strong class="num">{t.summary}</strong>
              <span class="t-small">
                {systemLabel(t.tune.system)}, {t.services.length} {t.services.length === 1 ? 'service' : 'services'}{t.configured ? ', the adapter is tuned here' : ''}
              </span>
            </span>
          </label>
        {/each}
      </div>
      <p class="t-small note">Streams are made from one transponder at a time, because the adapter receives one transponder.</p>
    {:else if current}
      <p class="t-small note"><span class="num">{current.summary}</span>{current.network_name ? `, network ${current.network_name}` : ''}</p>
    {/if}

    {#if current && !current.configured}
      <div class="info" role="note">
        <Icon name="warn" size={15} />
        This transponder is not the one the adapter is tuned to. Creating streams from it also retunes the adapter; you confirm that on the last step.
      </div>
    {/if}

    <div class="bar">
      <div class="chips" role="group" aria-label="Type">
        {#each [['all', 'All'], ['tv', 'TV'], ['radio', 'Radio']] as [key, label] (key)}
          <button type="button" class="chip" aria-pressed={filter.kind === key} onclick={() => (filter.kind = key as ServiceFilter['kind'])}>
            {label} <span class="n num">{kinds[key as 'all' | 'tv' | 'radio']}</span>
          </button>
        {/each}
      </div>
      <div class="chips" role="group" aria-label="Access">
        {#each [['all', 'Any'], ['free', 'Free'], ['scrambled', 'Scrambled']] as [key, label] (key)}
          <button type="button" class="chip" aria-pressed={filter.access === key} onclick={() => (filter.access = key as ServiceFilter['access'])}>
            {label} <span class="n num">{accessCounts[key as 'all' | 'free' | 'scrambled']}</span>
          </button>
        {/each}
      </div>
      <label class="search">
        <span class="sr-only">Search services</span>
        <Icon name="search" size={16} />
        <input type="search" class="field" bind:value={filter.query} placeholder="Search by name, provider or number" />
      </label>
    </div>

    <div class="scroll">
      <table class="tbl" data-table="scan-services">
        <thead>
          <tr>
            <th class="chk">
              <input type="checkbox" aria-label="Select all services shown" checked={allShownSelected} disabled={shown.length === 0} onchange={toggleShown} />
            </th>
            <th>Name</th>
            <th class="r">Program</th>
            <th class="r">LCN</th>
            <th>Type</th>
            <th>Provider</th>
            <th>Access</th>
            <th>Streams</th>
          </tr>
        </thead>
        <tbody>
          {#each shown as s (s.pnr)}
            <tr class:picked={selected.has(s.pnr)}>
              <td class="chk">
                <input type="checkbox" aria-label="Select {s.name ?? `service ${s.pnr}`}" checked={selected.has(s.pnr)} onchange={() => toggle(s.pnr)} />
              </td>
              <td class="svc-name">
                {s.name ?? `Service ${s.pnr}`}
                {#if taken.has(s.pnr)}<div class="t-small">Already read by stream {taken.get(s.pnr)}</div>{/if}
              </td>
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
            </tr>
          {:else}
            <tr><td colspan="8" class="empty">{all.length === 0 ? 'No services on this transponder.' : 'No services match this filter.'}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>

    <div class="foot">
      <span class="t-small num" aria-live="polite">{selected.size} of {all.length} selected</span>
      <span class="sp"></span>
      <button type="button" class="btn" onclick={onback}>Back</button>
      <button type="button" class="btn primary" disabled={selected.size === 0} onclick={onnext}>Choose outputs</button>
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
  .note {
    margin: 0;
  }
  .tps {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 8px;
  }
  .tp {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 9px 12px;
    border: 1px solid var(--line);
    border-radius: 8px;
    cursor: pointer;
  }
  .tp.on {
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 8%, var(--surface));
  }
  .tp span {
    display: flex;
    flex-direction: column;
  }
  .info {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 9px 12px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    border-radius: 8px;
    font-size: 13.5px;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 14px;
  }
  .chips {
    display: flex;
    gap: 6px;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-left: auto;
    color: var(--muted);
  }
  .search input {
    width: 260px;
    max-width: 100%;
  }
  .scroll {
    overflow-x: auto;
    max-height: 520px;
    overflow-y: auto;
    border: 1px solid var(--line);
    border-radius: 8px;
  }
  .chk {
    width: 36px;
    text-align: center;
  }
  .picked td {
    background: color-mix(in srgb, var(--accent) 7%, var(--surface));
  }
  .svc-name {
    font-weight: 600;
  }
  .scr {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--caution);
    font-weight: 500;
  }
  .empty {
    padding: 28px 16px;
    text-align: center;
    color: var(--muted);
  }
  .foot {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .sp {
    flex: 1;
  }
</style>
