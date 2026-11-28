<script lang="ts">
  // The DVB adapters of the config with their live state (topic `adapters`), and the devices
  // found on this machine. Settings change on the adapter page; nothing here polls: the list arrives
  // over the WebSocket and the devices are read once, with a button to read them again.
  import { onDestroy, onMount } from 'svelte';
  import type { AdapterDevice, AdapterRow } from '../lib/api-types';
  import { devicePath, snrFraction, snrText, signalFraction, signalText, berText, stateAdvice, STATE_META, systemLabel, usesOf } from '../lib/adapters';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { duration, int, bitrate } from '../lib/format';
  import { Selection } from '../lib/selection.svelte';
  import EntityBulkBar from '../lib/components/EntityBulkBar.svelte';
  import SelectCheck from '../lib/components/SelectCheck.svelte';
  import { live } from '../lib/live.svelte';
  import { adapterDevicesHref, adapterHref, newAdapterHref, streamHref } from '../lib/router.svelte';
  import { setPrefill } from '../lib/prefill';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { view }: { view: 'list' | 'devices' } = $props();

  onMount(() => live.watchAdapters());
  onDestroy(() => live.unwatchAdapters());

  const rank = (r: AdapterRow) => (STATE_META[r.status.state].bad ? 0 : 1);
  const rows = $derived(live.adapters.slice().sort((a, b) => rank(a) - rank(b)));

  const filterText: Record<string, string> = { none: 'Nothing', pids: 'PIDs', whole_ts: 'Whole stream' };

  const sel = new Selection();
  const order = $derived(rows.map((r) => r.id));
  $effect(() => sel.prune(live.adapters.map((a) => a.id)));

  async function restartOne(id: string): Promise<string | void> {
    if (live.adapters.find((a) => a.id === id)?.enabled === false) return 'it is disabled';
    await api.post(`/adapters/${encodeURIComponent(id)}/restart`);
  }

  function open(id: string) {
    window.location.hash = adapterHref(id);
  }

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

  $effect(() => {
    if (view === 'devices' && devices === null && !loadingDevices) void loadDevices();
  });

  function addFor(d: AdapterDevice) {
    setPrefill('adapter', { adapter: d.adapter, frontend: d.frontend, device_path: d.device_path ?? undefined, system: d.systems });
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

  const emptyText = $derived(
    !live.adaptersLoaded
      ? 'Loading the adapters.'
      : 'No adapters yet. An adapter keeps one DVB frontend tuned to one transponder, so streams can read services from it.',
  );
</script>

<PageHeader title="Adapters" context="DVB frontends that stay tuned to one transponder. Streams read their services from them.">
  {#snippet tabs()}
    <Tabs items={tabItems} current={view} href={tabHref} label="Adapter sections" />
  {/snippet}
  {#snippet actions()}
    {#if live.canEditConfig}
      <a class="btn primary" href={newAdapterHref()}><Icon name="plus" size={15} /> Add adapter</a>
    {:else if live.adaptersLoaded}
      <span class="t-small" role="note">Adapters can only be added by an administrator when the config is writable.</span>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if view === 'list'}
    <EntityBulkBar selection={sel} entity="adapters" noun="adapter" {order} restart={restartOne} />
    <div class="panel list">
      <table class="tbl">
        <thead>
          <tr>
            {#if auth.canAdmin}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed adapters" /></th>{/if}
            <th>Adapter</th>
            <th>Tuning</th>
            <th>State</th>
            <th>SNR</th>
            <th>Signal</th>
            <th class="r">BER</th>
            <th class="r">UNC</th>
            <th class="r">Bit rate</th>
            <th>Filter</th>
            <th>Streams</th>
          </tr>
        </thead>
        <tbody>
          {#each rows as r (r.id)}
            {@const st = r.status}
            {@const sig = st.signal}
            {@const uses = usesOf(r.id)}
            {@const meta = STATE_META[st.state]}
            <tr class="row" class:bad={meta.bad} class:off={st.state === 'disabled'} data-adapter={r.id} onclick={() => open(r.id)}>
              {#if auth.canAdmin}
                <td class="chk" onclick={(e) => e.stopPropagation()}><SelectCheck selection={sel} {order} id={r.id} label="Select {r.name ?? r.id}" /></td>
              {/if}
              <td class="c-name">
                <a href={adapterHref(r.id)} class="name display" onclick={(e) => e.stopPropagation()}>{r.name ?? r.id}</a>
                <div class="meta">
                  <span class="mono">{r.id}</span>
                  <span class="t-small mono">adapter{r.adapter}/frontend{r.frontend}</span>
                </div>
              </td>
              <td>
                <span class="tag kind">{systemLabel(r.system)}</span>
                <div class="num tune">{r.tune}</div>
              </td>
              <td>
                <AdapterStateMark state={st.state} />
                {#if st.state !== 'disabled'}<div class="t-small num">for {duration(Math.max(0, (live.now - st.since_ms) / 1000))}</div>{/if}
                {#if st.error}<div class="err t-small" title={st.error}>{st.error}</div>{/if}
              </td>
              <td>
                {#if sig}
                  <Meter fraction={snrFraction(sig)} text={snrText(sig)} label="Signal-to-noise ratio" tone={sig.lock ? 'ok' : 'bad'} />
                {:else}<span class="muted">-</span>{/if}
              </td>
              <td>
                {#if sig}
                  <Meter fraction={signalFraction(sig)} text={signalText(sig)} label="Signal strength" tone={sig.lock ? 'ok' : 'bad'} width={64} />
                {:else}<span class="muted">-</span>{/if}
              </td>
              <td class="r num">{sig ? berText(sig.ber) : '-'}</td>
              <td class="r num" class:warn={(sig?.unc_total ?? 0) > 0}>{sig?.unc_total != null ? int(sig.unc_total) : '-'}</td>
              <td class="r num">{st.state === 'locked' || st.state === 'scanning' ? bitrate(st.bitrate_bps) : '-'}</td>
              <td>
                <div>{filterText[st.filter_mode] ?? st.filter_mode}</div>
                {#if st.filter_mode === 'pids'}<div class="t-small num">{st.filter_count} PIDs</div>{/if}
              </td>
              <td>
                {#if uses.length === 0}
                  <span class="t-small">None</span>
                {:else}
                  <div class="num">{uses.length} {uses.length === 1 ? 'stream' : 'streams'}</div>
                  <div class="t-small names">
                    {#each uses.slice(0, 3) as u, i (u.stream + u.input)}<a href={streamHref(u.stream)} onclick={(e) => e.stopPropagation()}>{u.stream}</a>{i < Math.min(uses.length, 3) - 1 ? ', ' : ''}{/each}{uses.length > 3 ? `, +${uses.length - 3}` : ''}
                  </div>
                {/if}
              </td>
            </tr>
            {#if stateAdvice(st) && !st.error?.includes('EACCES')}
              <tr class="advice-row" class:bad={meta.bad}>
                <td colspan="11" class="advice t-small">{stateAdvice(st)}</td>
              </tr>
            {/if}
          {:else}
            <tr><td colspan="11" class="emptycell">{emptyText}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <div class="devhead">
      <p class="t-small">The frontends gammity found on this machine. Read once; use the button after plugging in a tuner.</p>
      <button type="button" class="btn small" onclick={loadDevices} disabled={loadingDevices}>
        <Icon name="restart" size={14} /> {loadingDevices ? 'Reading' : 'Read devices again'}
      </button>
    </div>
    {#if devicesFailure}
      <div class="panel alertbox bad">Could not read the devices: {devicesFailure}</div>
    {:else if devices === null}
      <div class="panel alertbox muted" aria-busy="true">Reading the devices.</div>
    {:else}
      <div class="panel list">
        <table class="tbl">
          <thead>
            <tr><th>Device</th><th>Node</th><th>Systems</th><th>Range</th><th>Access</th><th>Used by</th><th></th></tr>
          </thead>
          <tbody>
            {#each devices as d (`${d.adapter}/${d.frontend}`)}
              <tr class:bad={!d.accessible} data-device={`${d.adapter}/${d.frontend}`}>
                <td>
                  <strong>{d.name}</strong>
                  {#if d.device_path}<div class="t-small mono" title="Stable path of the card">{d.device_path}</div>{/if}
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
                    <a href={adapterHref(d.used_by)}>{d.used_by}</a>
                  {:else}<span class="t-small">Not used</span>{/if}
                </td>
                <td class="r">
                  {#if !d.used_by && d.accessible && live.canEditConfig}
                    <button type="button" class="btn small" onclick={() => addFor(d)}>Add adapter</button>
                  {:else if d.used_by && live.canEditConfig}
                    <a class="btn small" href={adapterHref(d.used_by, 'tuning')}>Edit adapter</a>
                  {/if}
                </td>
              </tr>
            {:else}
              <tr>
                <td colspan="7" class="emptycell">
                  No DVB devices found. Check that the tuner is connected and its driver is loaded; <code class="mono">ls /dev/dvb</code> lists what the kernel offers.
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
  .list .tbl th.chk,
  .list .tbl td.chk {
    width: 40px;
    padding-right: 0;
  }
  .list {
    overflow-x: auto;
  }
  .list .tbl td {
    padding: 12px;
    vertical-align: top;
  }
  .row {
    cursor: pointer;
  }
  .row td:first-child {
    box-shadow: inset 3px 0 0 var(--onair);
  }
  .row.bad td:first-child {
    box-shadow: inset 3px 0 0 var(--alarm);
  }
  .row.off td:first-child {
    box-shadow: inset 3px 0 0 var(--idle);
  }
  .row.bad td {
    background: color-mix(in srgb, var(--alarm) 5%, var(--surface));
  }
  .row.off .c-name,
  .row.off .tune {
    opacity: 0.6;
  }
  .name {
    font-size: 17px;
    font-weight: 600;
    text-decoration: none;
  }
  .name:hover {
    color: var(--accent);
  }
  .meta {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 10px;
    align-items: baseline;
  }
  .tune {
    margin-top: 3px;
  }
  .advice-row td {
    padding: 0 12px 10px 28px;
    border-bottom: 1px solid var(--line);
  }
  .advice-row.bad td {
    background: color-mix(in srgb, var(--alarm) 5%, var(--surface));
  }
  .advice {
    margin: 0;
  }
  .names a {
    text-decoration: none;
    color: var(--muted);
  }
  .names a:hover {
    color: var(--accent);
    text-decoration: underline;
  }
  .emptycell {
    padding: 40px 16px;
    text-align: center;
    color: var(--muted);
  }
  .devhead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px 16px;
  }
  .devhead p {
    margin: 0;
  }
  .alertbox {
    padding: 14px 16px;
  }
  .alertbox.muted {
    color: var(--muted);
  }
  .err,
  .bad.alertbox,
  td .err {
    color: var(--alarm);
  }
  .ok {
    color: var(--onair);
    font-weight: 500;
  }
  .warn {
    color: var(--caution);
  }
  .muted {
    color: var(--muted);
  }
  .r {
    text-align: right;
  }
  tr.bad td:not(.advice) .ok {
    color: var(--onair);
  }
</style>
