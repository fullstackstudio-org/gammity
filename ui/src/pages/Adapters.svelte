<script lang="ts">
  // The DVB adapters of the config with their live state (topic `adapters`), as cards, and the
  // devices found on this machine. Frequency, symbol rate and modulation are edited on the card;
  // the rest of an adapter's settings are on its page. Nothing here polls: the list arrives over the
  // WebSocket and the devices are read once, with a button to read them again.
  import { onDestroy, onMount } from 'svelte';
  import type { AdapterDevice, AdapterRow } from '../lib/api-types';
  import { devicePath, STATE_META, systemLabel } from '../lib/adapters';
  import { cardLabel, deviceFields, deviceState, isFree, recentError } from '../lib/devicepick';
  import { duration } from '../lib/format';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { int } from '../lib/format';
  import { Selection } from '../lib/selection.svelte';
  import EntityBulkBar from '../lib/components/EntityBulkBar.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import { live } from '../lib/live.svelte';
  import { adapterDevicesHref, adapterHref, newAdapterHref } from '../lib/router.svelte';
  import { setPrefill } from '../lib/prefill';
  import AdapterCard from '../lib/components/AdapterCard.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { view }: { view: 'list' | 'devices' } = $props();

  onMount(() => live.watchAdapters());
  onDestroy(() => live.unwatchAdapters());

  const rank = (r: AdapterRow) => (STATE_META[r.status.state].bad ? 0 : 1);
  const rows = $derived(live.adapters.slice().sort((a, b) => rank(a) - rank(b)));

  const sel = new Selection();
  /** The checkboxes of the bulk actions show after "Select", and stay while something is selected. */
  let selecting = $state(false);
  const selectable = $derived(selecting || sel.count > 0);
  const order = $derived(rows.map((r) => r.id));
  $effect(() => sel.prune(live.adapters.map((a) => a.id)));

  async function restartOne(id: string): Promise<string | void> {
    if (live.adapters.find((a) => a.id === id)?.enabled === false) return 'it is disabled';
    await api.post(`/adapters/${encodeURIComponent(id)}/restart`);
  }

  // "3 adapters: 1 locked, 1 no lock, 1 off": the state counts in the order of the state list.
  const counts = $derived.by(() => {
    const by = new Map<string, number>();
    for (const r of rows) by.set(r.status.state, (by.get(r.status.state) ?? 0) + 1);
    return (Object.keys(STATE_META) as (keyof typeof STATE_META)[])
      .filter((k) => by.has(k))
      .map((k) => ({ n: by.get(k) ?? 0, label: STATE_META[k].label.toLowerCase(), bad: STATE_META[k].bad }));
  });

  // ---- devices ---------------------------------------------------------------------------

  let devices = $state.raw<AdapterDevice[] | null>(null);
  let devicesFailure = $state<string | null>(null);
  let loadingDevices = $state(false);

  async function loadDevices() {
    loadingDevices = true;
    devicesFailure = null;
    try {
      devices = await api.get<AdapterDevice[]>('/adapters/devices');
    } catch (e) {
      devicesFailure = errorText(e);
    } finally {
      loadingDevices = false;
    }
  }

  // The cards show device names and offer the systems of the device, so the list is read at once.
  onMount(() => void loadDevices());

  const freeDevices = $derived((devices ?? []).filter((d) => isFree(d)));
  const usedCount = $derived((devices ?? []).filter((d) => d.used_by).length);

  function addFor(d: AdapterDevice) {
    setPrefill('adapter', { ...deviceFields(d), system: d.systems });
    window.location.hash = newAdapterHref();
  }

  const range = (d: AdapterDevice) => {
    if (d.frequency_max_khz <= 0 || d.frequency_max_khz >= 4_000_000_000) return '-';
    const mhz = (khz: number) => int(Math.round(khz / 1000));
    return `${mhz(d.frequency_min_khz)} to ${mhz(d.frequency_max_khz)} MHz`;
  };

  const tabItems = [
    { key: 'list' as const, label: 'Adapters' },
    { key: 'devices' as const, label: 'Devices' },
  ];
  const tabHref = (key: 'list' | 'devices') => (key === 'list' ? '#/adapters' : adapterDevicesHref());
</script>

<PageHeader
  title="DVB"
  context="Tuners that stay on one transponder. Streams read their services from them."
  add={live.canEditConfig ? { href: newAdapterHref(), label: 'Add adapter' } : undefined}
>
  {#snippet tabs()}
    <Tabs items={tabItems} current={view} href={tabHref} label="Adapter sections" />
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if view === 'list'}
    {#if !live.adaptersLoaded}
      <p class="quiet" aria-busy="true">Loading the adapters.</p>
    {:else if rows.length === 0}
      <EmptyState art="adapters" title="No DVB adapters configured." text="An adapter keeps one tuner on one transponder, so streams can read services from it.">
        {#if live.canEditConfig}
          <a class="btn primary" href={newAdapterHref()}><Icon name="plus" size={15} /> Add adapter</a>
        {:else}
          <span class="t-small">Adapters can only be added by an administrator when the config is writable.</span>
        {/if}
      </EmptyState>
      {#if freeDevices.length > 0 && live.canEditConfig}
        <section class="found" aria-label="Tuners found on this machine">
          <h2>{freeDevices.length} {freeDevices.length === 1 ? 'tuner' : 'tuners'} found on this machine</h2>
          <ul>
            {#each freeDevices as d (`${d.adapter}/${d.frontend}`)}
              <li>
                <span><strong>{d.name}</strong> <span class="t-small mono">{devicePath(d.adapter, d.frontend).replace('/dev/dvb/', '')}</span></span>
                <button type="button" class="btn small" onclick={() => addFor(d)}>Add</button>
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    {:else}
      <div class="summary">
        <h2 class="sum">
          <span class="num">{rows.length}</span> {rows.length === 1 ? 'adapter' : 'adapters'}
          {#if counts.length > 0}<span class="colon">:</span>{/if}
          {#each counts as c, i (c.label)}<span class="cnt" class:bad={c.bad}><span class="num">{c.n}</span> {c.label}</span>{i < counts.length - 1 ? ',' : ''}{/each}
        </h2>
        {#if auth.canAdmin && rows.length > 1}
          {#if selectable}
            <span class="all">
              <label><SelectCheck selection={sel} {order} label="Select all listed adapters" /> <span class="t-small">Select all</span></label>
              <button type="button" class="btn ghost small" onclick={() => { selecting = false; sel.clear(); }}>Done</button>
            </span>
          {:else}
            <button type="button" class="btn ghost small" onclick={() => (selecting = true)}>Select</button>
          {/if}
        {/if}
      </div>
      <EntityBulkBar selection={sel} entity="adapters" noun="adapter" {order} restart={restartOne} />
      <div class="grid">
        {#each rows as r (r.id)}
          <AdapterCard row={r} devices={devices ?? []} selection={sel} {selectable} {order} />
        {/each}
      </div>
    {/if}
  {:else}
    <div class="devhead">
      <p class="t-small">
        The tuners gammity found on this machine{devices ? `: ${freeDevices.length} free, ${usedCount} used by adapters` : ''}. Read once; use the
        button after plugging in a tuner.
      </p>
      <button type="button" class="btn small" onclick={loadDevices} disabled={loadingDevices}>
        <Icon name="restart" size={14} /> {loadingDevices ? 'Reading' : 'Read devices again'}
      </button>
    </div>
    {#if devicesFailure}
      <p class="fail">Could not read the devices: {devicesFailure}</p>
    {:else if devices === null}
      <p class="quiet" aria-busy="true">Reading the devices.</p>
    {:else if devices.length === 0}
      <EmptyState art="adapters" title="No DVB devices found." text="Check that the tuner is connected and its driver is loaded. The command ls /dev/dvb lists what the kernel offers." />
    {:else}
      <div class="panel list">
        <table class="tbl">
          <thead>
            <tr><th>Device</th><th>Node</th><th>Systems</th><th>Range</th><th>Access</th><th>Use</th><th></th></tr>
          </thead>
          <tbody>
            {#each devices as d (`${d.adapter}/${d.frontend}`)}
              {@const st = deviceState(d, null)}
              {@const err = recentError(d, live.now)}
              <tr data-device={`${d.adapter}/${d.frontend}`}>
                <td>
                  <strong>{d.name}</strong>
                  {#if cardLabel(d)}<div class="t-small">{cardLabel(d)}</div>{/if}
                  {#if d.device_path}<div class="t-small mono" title="Stable path of the card">{d.device_path}</div>{/if}
                  {#if err}
                    <div class="t-small warn"><Icon name="warn" size={13} /> Driver error {duration(err.ago / 1000)} ago: {err.message}</div>
                  {/if}
                </td>
                <td class="mono">{devicePath(d.adapter, d.frontend)}</td>
                <td>
                  {#each d.systems as s (s)}<span class="tag kind">{systemLabel(s)}</span>{' '}{/each}
                </td>
                <td class="num">{range(d)}</td>
                <td>
                  {#if d.accessible}
                    <span class="ok">Accessible</span>
                  {:else}
                    <span class="err"><Icon name="warn" size={14} /> Not accessible</span>
                    <div class="t-small err">{d.access_error ?? 'The device nodes cannot be opened.'}</div>
                    <div class="t-small">Add the service user to the video group and restart gammity (see docs/dvb.md).</div>
                  {/if}
                </td>
                <td>
                  {#if d.used_by}
                    <span class="used">Used by <a href={adapterHref(d.used_by)}>{d.used_by}</a></span>
                  {:else if st === 'process'}
                    <span class="used">In use by {(d.held_by ?? []).join(', ')}</span>
                  {:else if d.accessible}
                    <span class="free">Free</span>
                  {:else}<span class="t-small">-</span>{/if}
                  {#if d.used_by && (d.held_by ?? []).length > 0}<div class="t-small">Also held open by {(d.held_by ?? []).join(', ')}</div>{/if}
                  {#if (d.also_wanted_by ?? []).length > 0}
                    <div class="t-small err">Also named by {(d.also_wanted_by ?? []).join(', ')}: only one adapter can have it.</div>
                  {/if}
                </td>
                <td class="r">
                  {#if isFree(d) && live.canEditConfig}
                    <button type="button" class="btn small" onclick={() => addFor(d)}>Add adapter</button>
                  {:else if d.used_by && live.canEditConfig}
                    <a class="btn small" href={adapterHref(d.used_by, 'tuning')}>Edit adapter</a>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</div>

<style>
  .summary {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .sum {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .sum .colon {
    margin-left: -2px;
  }
  .cnt {
    margin-left: var(--s-1);
    font-weight: 500;
    color: var(--ink-2);
  }
  .cnt.bad {
    color: var(--alarm);
  }
  .all {
    display: inline-flex;
    align-items: center;
    gap: var(--s-3);
  }
  .all label {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    cursor: pointer;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 380px), 1fr));
    gap: var(--s-4);
  }
  .found {
    max-width: 560px;
    margin: 0 auto;
    width: 100%;
  }
  .found h2 {
    margin: 0 0 var(--s-2);
    font-size: var(--t-body);
    font-weight: 600;
  }
  .found ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .found li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-2) 0;
    border-top: 1px solid var(--line);
  }
  .quiet {
    margin: 0;
    color: var(--ink-2);
  }
  .fail {
    margin: 0;
    color: var(--alarm);
  }
  .list {
    overflow-x: auto;
  }
  .list .tbl td {
    vertical-align: top;
  }
  .devhead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-2) var(--s-4);
  }
  .devhead p {
    margin: 0;
  }
  .err {
    color: var(--alarm);
  }
  .ok,
  .free {
    color: var(--onair);
    font-weight: 500;
  }
  .used,
  .warn {
    color: var(--warn);
  }
  .used {
    white-space: nowrap;
  }
  .warn {
    display: flex;
    gap: 4px;
    align-items: center;
  }
</style>
