<script lang="ts">
  // One DVB adapter: state and signal now, five minutes of SNR, BER and bit rate, the services of
  // the transponder (with a shortcut to make a stream of one), the demux filters and the events.
  // Everything arrives over the WebSocket topic `adapter:<id>`; the first REST read only makes the
  // page show something before the first message and tells a missing adapter from a quiet one.
  import { onDestroy, onMount } from 'svelte';
  import type { AdapterDetail, AdapterEventInfo, AdapterService } from '../lib/api-types';
  import {
    STATE_META,
    berText,
    devicePath,
    serviceTypeLabel,
    signalFraction,
    signalText,
    slug,
    snrFraction,
    snrText,
    stateAdvice,
    systemLabel,
    usesOf,
  } from '../lib/adapters';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, clock, dateTime, duration, hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { followLabel } from '../lib/descramble';
  import { setPrefill } from '../lib/prefill';
  import { adapterHref, adapterScanHref, adapterTabs, newAdapterHref, newStreamHref, router, streamHref, type AdapterTab } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import T2miPanel from '../lib/components/T2miPanel.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import AdvancedJson from '../lib/components/AdvancedJson.svelte';
  import EditBar from '../lib/components/EditBar.svelte';
  import EditNotices from '../lib/components/EditNotices.svelte';
  import SettingsPanel from '../lib/components/SettingsPanel.svelte';
  import { EditSession } from '../lib/editsession.svelte';
  import { adapterKind } from '../lib/editkinds';
  import Field from '../lib/form/Field.svelte';
  import FormScope from '../lib/form/FormScope.svelte';
  import type { AdapterDevice } from '../lib/api-types';
  import { isSatellite } from '../lib/adapters';

  let { id: idProp, tab }: { id: string | null; tab: AdapterTab } = $props();

  // svelte-ignore state_referenced_locally
  const creating = idProp === null;
  // svelte-ignore state_referenced_locally
  const id = idProp ?? '';

  let missing = $state(false);
  let failure = $state<string | null>(null);
  let restarting = $state(false);

  // svelte-ignore state_referenced_locally
  const watched = id;
  onMount(() => {
    if (creating) return;
    live.watchAdapter(watched);
    void api
      .get<AdapterDetail>(`/adapters/${encodeURIComponent(watched)}`)
      .then((d) => live.seedAdapterDetail(d))
      .catch((e) => {
        if (e instanceof ApiFailure && e.code === 'adapter_not_found') missing = true;
        else failure = errorText(e);
      });
  });
  onDestroy(() => {
    if (!creating) live.unwatchAdapter(watched);
  });

  const detail = $derived(live.adapterDetails[id]);
  const samples = $derived(live.adapterSamples[id] ?? []);
  const events = $derived<AdapterEventInfo[]>(live.adapterEvents[id] ?? []);
  const uses = $derived(usesOf(id));
  const status = $derived(detail?.status);
  const signal = $derived(status?.signal ?? null);
  const advice = $derived(status ? stateAdvice(status) : null);

  async function restart() {
    restarting = true;
    try {
      await api.post(`/adapters/${encodeURIComponent(id)}/restart`);
      toasts.show('ok', `Adapter ${id} restarted.`);
    } catch (e) {
      toasts.show('bad', `Adapter ${id} not restarted: ${errorText(e)}`);
    } finally {
      restarting = false;
    }
  }

  // ---- charts ----------------------------------------------------------------------------

  const times = $derived(samples.map((s) => s.time_ms));
  const domain = $derived<[number, number]>(
    (() => {
      const end = samples.length > 0 ? samples[samples.length - 1].time_ms : live.now;
      return [end - 5 * 60_000, end];
    })(),
  );
  const snrInDb = $derived(samples.some((s) => s.snr_db != null) || !samples.some((s) => s.snr_pct != null));
  const snrSeries = $derived<ChartSeries[]>([
    {
      key: 'snr',
      label: snrInDb ? 'SNR (dB)' : 'SNR (%)',
      color: 'var(--accent)',
      values: samples.map((s) => (snrInDb ? s.snr_db : s.snr_pct) ?? 0),
      area: true,
      format: (v) => (snrInDb ? `${v.toFixed(1)} dB` : `${Math.round(v)}%`),
    },
  ]);
  // Bit error rates are tiny; the axis counts in units of the largest power of ten present.
  const berExp = $derived.by(() => {
    const max = Math.max(0, ...samples.map((s) => s.ber ?? 0));
    return max > 0 ? Math.floor(Math.log10(max)) : -6;
  });
  const berSeries = $derived<ChartSeries[]>([
    {
      key: 'ber',
      label: `BER (x10^${berExp})`,
      color: 'var(--caution)',
      values: samples.map((s) => (s.ber ?? 0) / Math.pow(10, berExp)),
      format: (v) => `${(v * Math.pow(10, berExp)).toExponential(1)}`,
    },
  ]);
  const rateSeries = $derived<ChartSeries[]>([
    {
      key: 'rate',
      label: 'Bit rate',
      color: 'var(--series2)',
      values: samples.map((s) => s.bitrate_bps),
      area: true,
      format: (v) => bitrate(v),
    },
  ]);

  // ---- services --------------------------------------------------------------------------

  const services = $derived(detail?.services.services ?? []);

  function uniqueStreamId(base: string): string {
    const root = base === '' ? `${id}-service` : base;
    let candidate = root;
    for (let n = 2; live.order.includes(candidate); n += 1) candidate = `${root}-${n}`;
    return candidate;
  }

  function createStream(s: AdapterService) {
    const name = s.name ?? `Service ${s.pnr}`;
    setPrefill('stream', {
      id: uniqueStreamId(slug(s.name ?? '') || `${id}-${s.pnr}`),
      name,
      inputs: [{ type: 'dvb', id: 'dvb', adapter: id, pnr: s.pnr }],
      outputs: [],
    });
    window.location.hash = newStreamHref();
  }

  const streamsOfPnr = (pnr: number) => uses.filter((u) => u.pnr === pnr);

  function elementary(s: AdapterService): string {
    const count = (kind: string) => s.streams.filter((e) => e.kind === kind).length;
    const parts: string[] = [];
    if (count('video') > 0) parts.push(`${count('video')} video`);
    if (count('audio') > 0) parts.push(`${count('audio')} audio`);
    return parts.length > 0 ? parts.join(', ') : '-';
  }

  const eventText: Record<string, string> = {
    lock: 'Locked',
    lock_lost: 'Lost lock',
    retune: 'Retuned',
    restart: 'Restarted',
    device_lost: 'Device lost',
    filter_fallback: 'Filters fell back to the whole stream',
  };
  const eventBad = (e: AdapterEventInfo) => e.kind === 'lock_lost' || e.kind === 'device_lost';

  const filterExplain = $derived.by(() => {
    if (!status) return '';
    if (status.filter_mode === 'pids') return `The demux passes ${status.filter_count} PIDs: only what the streams on this adapter need.`;
    if (status.filter_mode === 'whole_ts') {
      return 'The demux passes the whole transport stream. This happens when filtering is off in the config, when the card has too few filters, or when a stream needs everything.';
    }
    return 'No stream reads from this adapter, so nothing is filtered or read.';
  });
  const pids = $derived(detail?.filters.pids ?? []);
  const CI_STATE: Record<string, string> = {
    no_module: 'No module',
    resetting: 'Resetting',
    initialising: 'Starting up',
    ready: 'Ready',
    error: 'Error',
  };
  const CI_PROGRAM: Record<string, string> = {
    waiting: 'Waiting',
    descrambling: 'Descrambling',
    ci_limit: 'Over max_services',
  };
  const cfg = $derived((detail?.config ?? {}) as { pid_filter?: string });

  // ---- settings (the edit session) --------------------------------------------------------

  // svelte-ignore state_referenced_locally
  const s = creating ? new EditSession(adapterKind, 'new') : new EditSession(adapterKind, 'edit', id);
  s.goTab = (t) => {
    window.location.hash = creating ? newAdapterHref(t as AdapterTab) : adapterHref(id, t as AdapterTab);
  };
  $effect(() => s.syncCtx());

  onMount(() => {
    void s.load();
    // A form with unsaved changes asks before the page is left; moving between the tabs is fine.
    const here = creating ? '#/adapters/+new' : adapterHref(id);
    const stay = (next: string) => next === here || next.startsWith(`${here}/`) || next.startsWith(`${here}?`);
    return router.guardLeave((next) => !s.dirty || stay(next) || window.confirm('Discard your unsaved changes?'));
  });

  const settingsTab = $derived(adapterTabs.find((t) => t.key === tab)?.settings === true);
  const isCi = $derived(s.draft?.type === 'ci');
  const isSatip = $derived(s.draft?.type === 'satip');
  const satellite = $derived(isSatellite(s.draft?.tune?.system));
  $effect.pre(() => {
    if (s.draft?.type === 'satip' && !s.draft.satip) s.draft.satip = { host: '' };
  });
  $effect.pre(() => {
    if (s.draft?.type === 'ci' && !s.draft.ci) s.draft.ci = {};
  });

  /** An external CI adapter has one page of settings, and no tuner, filters or services. */
  const tabItems = $derived(
    adapterTabs
      .filter((t) => (!creating || t.settings) && !(isCi && ['tuning', 'filters', 'ci', 'services'].includes(t.key)))
      .map((t) => ({
        key: t.key,
        label: t.label,
        count: t.key === 'services' ? services.length : t.key === 'events' ? events.length : undefined,
        dirty: s.dirtyTabs.has(t.key),
        problems: s.problemsIn(t.key),
      })),
  );

  // ---- hardware ---------------------------------------------------------------------------

  let devices = $state.raw<AdapterDevice[]>([]);
  onMount(() => {
    void api
      .get<AdapterDevice[]>('/adapters/devices')
      .then((d) => (devices = d))
      .catch(() => undefined);
  });
  const deviceKey = $derived(`${s.draft?.adapter ?? 0}/${s.draft?.frontend ?? 0}`);
  const picked = $derived(devices.find((d) => `${d.adapter}/${d.frontend}` === deviceKey));

  function pickDevice(e: Event) {
    const value = (e.currentTarget as HTMLSelectElement).value;
    if (value === '') return;
    const d = devices.find((x) => `${x.adapter}/${x.frontend}` === value);
    if (!d) return;
    s.draft.adapter = d.adapter;
    s.draft.frontend = d.frontend === 0 ? undefined : d.frontend;
    s.draft.device_path = d.device_path ?? undefined;
  }
</script>

{#snippet lead()}
  <div class="lead">
    {#if creating}
      <p class="context">Add a DVB adapter to the config file.</p>
    {:else}
      <p class="context">
        <span class="mono">{id}</span>
        {#if detail}
          <span class="tag kind">{systemLabel(detail.system)}</span>
          <span class="num">{detail.tune}</span>
          <span class="mono t-small">{devicePath(detail.adapter, detail.frontend)}</span>
        {/if}
      </p>
    {/if}
  </div>
{/snippet}

<PageHeader
  plain
  crumbs={[{ label: 'DVB adapters', href: '#/adapters' }, { label: creating ? 'New adapter' : (detail?.name ?? id) }]}
  {lead}
>
  {#snippet tabs()}
    <Tabs
      items={tabItems}
      current={tab}
      href={(key) => (creating ? newAdapterHref(key) : adapterHref(id, key))}
      label="Adapter sections"
    />
  {/snippet}
  {#snippet actions()}
    {#if !creating}
      <div class="acts">
        {#if auth.canAdmin}
          <a class="btn primary" href={adapterScanHref(id)} class:disabled={!detail}><Icon name="search" size={15} /> Scan for services</a>
          <ConfirmButton
            label="Restart adapter"
            confirmText="Reception stops for a moment. Restart?"
            busy={restarting}
            disabled={!detail}
            onconfirm={restart}
          >
            {#snippet icon()}<Icon name="restart" size={14} />{/snippet}
          </ConfirmButton>
        {/if}
      </div>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if missing || s.missing}
    <div class="panel box bad">
      <strong>This adapter is not in the config.</strong>
      It may have been removed. <a href="#/adapters">Go to the adapter list</a>.
    </div>
  {:else if !creating && failure && !detail}
    <div class="panel box bad">Could not read the adapter: {failure}</div>
  {:else if !creating && (!detail || !status)}
    <div class="panel box muted" aria-busy="true">Loading the adapter.</div>
  {:else if creating && !s.editable}
    <EditNotices {s} />
    <div class="panel box muted">Adapters are added by an administrator.</div>
  {:else}
    {#if settingsTab}<EditNotices {s} />{/if}

    {#snippet settingsOnly(body: import('svelte').Snippet)}
      {#if s.failure}
        <div class="panel box bad">Could not open the settings: {s.failure}</div>
      {:else if !s.ctx || !s.loaded}
        <div class="panel box muted" aria-busy="true">Loading the settings.</div>
      {:else}
        <FormScope ctx={s.ctx}>{@render body()}</FormScope>
      {/if}
    {/snippet}

    {#snippet meters()}
      {#if status}
        <div class="meters">
          <div>
            <div class="t-label">SNR</div>
            {#if signal}<Meter fraction={snrFraction(signal)} text={snrText(signal)} label="Signal-to-noise ratio" tone={signal.lock ? 'ok' : 'bad'} width={140} />{:else}<span class="muted">-</span>{/if}
          </div>
          <div>
            <div class="t-label">Signal</div>
            {#if signal}<Meter fraction={signalFraction(signal)} text={signalText(signal)} label="Signal strength" tone={signal.lock ? 'ok' : 'bad'} width={140} />{:else}<span class="muted">-</span>{/if}
          </div>
          <div>
            <div class="t-label">BER</div>
            <div class="big num">{signal ? berText(signal.ber) : '-'}</div>
          </div>
          <div>
            <div class="t-label">Lock</div>
            <div class="big">{signal?.lock ? 'Locked' : 'No lock'}</div>
          </div>
        </div>
      {/if}
    {/snippet}

    {#if tab === 'overview'}
      {#if detail && status}
        <section class="panel" aria-label="State and signal">
        <div class="panel-head">
          <AdapterStateMark state={status.state} />
          {#if status.state !== 'disabled'}<span class="t-small num">for {duration(Math.max(0, (live.now - status.since_ms) / 1000))}</span>{/if}
        </div>
        <div class="state-body">
          {#if status.error}<p class="err">{status.error}</p>{/if}
          {#if advice}<p class="advice" class:bad={STATE_META[status.state].bad}>{advice}</p>{/if}
          <div class="meters">
            <div>
              <div class="t-label">SNR</div>
              {#if signal}<Meter fraction={snrFraction(signal)} text={snrText(signal)} label="Signal-to-noise ratio" tone={signal.lock ? 'ok' : 'bad'} width={140} />{:else}<span class="muted">-</span>{/if}
            </div>
            <div>
              <div class="t-label">Signal</div>
              {#if signal}<Meter fraction={signalFraction(signal)} text={signalText(signal)} label="Signal strength" tone={signal.lock ? 'ok' : 'bad'} width={140} />{:else}<span class="muted">-</span>{/if}
            </div>
            <div>
              <div class="t-label">BER</div>
              <div class="big num">{signal ? berText(signal.ber) : '-'}</div>
            </div>
            <div>
              <div class="t-label">Uncorrected blocks</div>
              <div class="big num" class:warn={(signal?.unc_total ?? 0) > 0}>{signal?.unc_total != null ? int(signal.unc_total) : '-'}</div>
            </div>
            <div>
              <div class="t-label">Bit rate</div>
              <div class="big num">{status.state === 'locked' || status.state === 'scanning' ? bitrate(status.bitrate_bps) : '-'}</div>
            </div>
          </div>
          {#if signal}
            <div class="bits" aria-label="Frontend status bits">
              {#each ['signal', 'carrier', 'viterbi', 'sync', 'lock'] as bit (bit)}
                <span class="bit" class:on={signal.bits.includes(bit)}>
                  <svg width="9" height="9" viewBox="0 0 10 10" aria-hidden="true">
                    {#if signal.bits.includes(bit)}<circle cx="5" cy="5" r="4.5" fill="currentColor" />{:else}<circle cx="5" cy="5" r="3.6" fill="none" stroke="currentColor" stroke-width="1.6" />{/if}
                  </svg>
                  {bit}<span class="sr-only">{signal.bits.includes(bit) ? ' set' : ' not set'}</span>
                </span>
              {/each}
            </div>
          {/if}
          <dl class="facts">
            <div><dt>Retunes</dt><dd class="num">{int(status.retunes)}</dd></div>
            <div><dt>Restarts</dt><dd class="num">{int(status.restarts)}</dd></div>
            <div><dt>Receiver buffer overflows</dt><dd class="num" class:warn={status.dvr_overflows > 0}>{int(status.dvr_overflows)}</dd></div>
            <div><dt>Readers</dt><dd class="num">{int(status.subscribers)}</dd></div>
          </dl>
          {#if status.unicable}
            {@const uni = status.unicable}
            <dl class="facts" aria-label="Unicable">
              <div><dt>Unicable</dt><dd class="num">{uni.version === 2 ? 'II (EN 50607)' : 'I (EN 50494)'}</dd></div>
              <div><dt>User band (SCR)</dt><dd class="num">{uni.scr}</dd></div>
              <div><dt>User band frequency</dt><dd class="num">{uni.user_band_mhz} MHz</dd></div>
              <div><dt>Last command</dt><dd class="mono">{uni.last_command ?? 'none yet'}</dd></div>
            </dl>
          {/if}
        </div>
      </section>

        {#if status.t2mi}<T2miPanel t2mi={status.t2mi} subject="adapter {id}" />{/if}

        {#if status.ci}
        {@const ci = status.ci}
        <section class="panel" aria-label="CI module">
          <div class="panel-head">
            CI module
            <span class="tag" class:ok={ci.state === 'ready'} class:bad={ci.state === 'error'}>{CI_STATE[ci.state]}</span>
          </div>
          <div class="state-body">
            {#if ci.error}<p class="err">{ci.error}</p>{/if}
            <dl class="facts">
              <div><dt>Module</dt><dd>{ci.module ?? '-'}</dd></div>
              <div><dt>CA systems</dt><dd class="mono">{ci.caids.length ? ci.caids.join(', ') : '-'}</dd></div>
              <div><dt>ca_pmt sent</dt><dd class="num">{int(ci.ca_pmts)}</dd></div>
              <div><dt>Slot resets</dt><dd class="num" class:warn={ci.resets > 0}>{int(ci.resets)}</dd></div>
              <div><dt>Date-time answers</dt><dd class="num">{int(ci.date_times)}</dd></div>
              <div><dt>Menus closed</dt><dd class="num">{int(ci.mmi_closed)}</dd></div>
            </dl>
            {#if ci.programs.length === 0}
              <p class="t-small">No running stream wants a program of this adapter descrambled by the module.</p>
            {:else}
              <table class="tbl">
                <thead><tr><th>Program</th><th>State</th></tr></thead>
                <tbody>
                  {#each ci.programs as p (p.pnr)}
                    <tr>
                      <td class="num">{p.pnr}</td>
                      <td><span class="tag" class:ok={p.state === 'descrambling'} class:bad={p.state === 'ci_limit'}>{CI_PROGRAM[p.state]}</span></td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            {/if}
          </div>
        </section>
      {/if}
      {/if}

      {#snippet general()}
        <SettingsPanel title="General">
          <div class="fgrid">
            <Field node={s.props.id} bind:value={s.draft.id} path="id" required />
            <Field node={s.props.name} bind:value={s.draft.name} path="name" />
            <Field node={s.props.enabled} bind:value={s.draft.enabled} path="enabled" label="Enabled (the adapter stays tuned)" />
            <Field node={s.props.type} bind:value={s.draft.type} path="type" label="Kind of adapter" />
          </div>
          {#if s.renamed}
            <p class="note">
              Saving renames this adapter to <strong class="mono">{s.mine.id}</strong>. The adapter retunes under the new id; the
              inputs and EPG sources that name it are updated in the same change.
            </p>
          {/if}
          {#if isCi}
            <p class="intro">An external CI card: the multiplex is written through the card and read back descrambled. It needs no tuner.</p>
            <div class="fgrid">
              <Field node={s.props.multiplex} bind:value={s.draft.multiplex} path="multiplex" required label="Multiplex to descramble" />
              <Field node={s.props.bitrate_mbps} bind:value={s.draft.bitrate_mbps} path="bitrate_mbps" />
              <Field node={s.props.adapter} bind:value={s.draft.adapter} path="adapter" label="DVB adapter number" />
            </div>
            <Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CI card" required />
          {/if}
          {#if isSatip}
            <p class="intro">A frontend of a SAT>IP server on the network. The server drives the LNB and the switches; gammity only asks for the transponder, so the LNB and DiSEqC settings do not apply. Not yet tested against real SAT>IP hardware.</p>
            <Field node={s.props.satip} bind:value={s.draft.satip} path="satip" label="SAT>IP server" required />
          {/if}
        </SettingsPanel>
        {#if !isCi && !isSatip}
          <SettingsPanel title="Hardware">
            {#if !s.ctx?.plain}
              <div class="f">
                <label for="hw-device">Device found on this machine</label>
                <select id="hw-device" class="field" disabled={s.saving} onchange={pickDevice}>
                  <option value="">{devices.length === 0 ? 'No devices found' : 'Pick a device to fill in the numbers'}</option>
                  {#each devices as d (`${d.adapter}/${d.frontend}`)}
                    <option value={`${d.adapter}/${d.frontend}`} selected={`${d.adapter}/${d.frontend}` === deviceKey}>
                      {d.name} ({devicePath(d.adapter, d.frontend)}){d.used_by && d.used_by !== id ? `, used by ${d.used_by}` : ''}{d.accessible ? '' : ', not accessible'}
                    </option>
                  {/each}
                </select>
                {#if picked && !picked.accessible}
                  <p class="err">{picked.access_error ?? 'The device cannot be opened.'} Add the service user to the video group (see docs/dvb.md).</p>
                {:else if picked && !picked.systems.some((x) => s.draft?.tune?.system === x || (x.startsWith('dvbc') && s.draft?.tune?.system === 'dvbc'))}
                  <p class="err">This device supports {picked.systems.map(systemLabel).join(', ')}, not {systemLabel(s.draft?.tune?.system ?? '')}.</p>
                {:else if picked && picked.used_by && picked.used_by !== id}
                  <p class="err">Adapter {picked.used_by} already uses this device.</p>
                {:else}
                  <p class="hint">Or type the numbers below; they match <code class="mono">/dev/dvb/adapterN/frontendM</code>.</p>
                {/if}
              </div>
            {/if}
            <div class="fgrid">
              <Field node={s.props.adapter} bind:value={s.draft.adapter} path="adapter" />
              <Field node={s.props.frontend} bind:value={s.draft.frontend} path="frontend" />
              <Field node={s.props.device_path} bind:value={s.draft.device_path} path="device_path" />
            </div>
          </SettingsPanel>
          <SettingsPanel title="T2-MI" intro="For a transponder that carries a T2-MI feed: take the inner stream of one PLP out of it. The services of this adapter are then those of the inner stream. Not verified on real hardware.">
            <Field node={s.props.t2mi} bind:value={s.draft.t2mi} path="t2mi" label="T2-MI decapsulation" />
          </SettingsPanel>
        {/if}
      {/snippet}
      {@render settingsOnly(general)}

      {#if detail && status}
        <div class="charts">
        <section class="panel chart" aria-label="SNR, last five minutes">
          <div class="panel-head">Signal-to-noise ratio</div>
          <div class="cbody">
            <Chart {times} series={snrSeries} {domain} height={170} left={{ kind: 'count', minTop: snrInDb ? 20 : 100 }} label="SNR of the last five minutes" empty="No signal readings yet." />
          </div>
        </section>
        <section class="panel chart" aria-label="BER, last five minutes">
          <div class="panel-head">Bit error rate</div>
          <div class="cbody">
            <Chart {times} series={berSeries} {domain} height={170} left={{ kind: 'count', minTop: 4 }} label="Bit error rate of the last five minutes" empty="No signal readings yet." />
          </div>
        </section>
        <section class="panel chart" aria-label="Bit rate, last five minutes">
          <div class="panel-head">Bit rate</div>
          <div class="cbody">
            <Chart {times} series={rateSeries} {domain} height={170} left={{ kind: 'rate', minTop: 1 }} label="Bit rate of the last five minutes" empty="No data yet." />
          </div>
        </section>
      </div>

        <section class="panel" aria-label="Streams on this adapter">
        <div class="panel-head">Streams</div>
        {#if uses.length === 0}
          <p class="pad t-small">No stream reads from this adapter. Make one from a service on the <a href={adapterHref(id, 'services')}>Services</a> tab.</p>
        {:else}
          <table class="tbl">
            <thead><tr><th>Stream</th><th>Input</th><th>Reads</th></tr></thead>
            <tbody>
              {#each uses as u (u.stream + u.input)}
                <tr>
                  <td><a href={streamHref(u.stream)}>{u.streamName}</a> <span class="t-small mono">{u.stream}</span></td>
                  <td class="mono">{u.input}</td>
                  <td>{u.pnr !== null ? `Program ${u.pnr}` : 'The whole transponder'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      </section>
      {/if}
    {:else if tab === 'tuning'}
      {#if detail && status}
        <section class="panel" aria-label="Signal now">
          <div class="panel-head">
            <AdapterStateMark state={status.state} />
            {#if status.state !== 'disabled'}<span class="t-small num">for {duration(Math.max(0, (live.now - status.since_ms) / 1000))}</span>{/if}
            {#if detail.tune}<span class="t-small num aside">{detail.tune}</span>{/if}
          </div>
          <div class="state-body">
            {#if status.error}<p class="err">{status.error}</p>{/if}
            {@render meters()}
          </div>
        </section>
      {/if}
      {#snippet tuningBody()}
        <SettingsPanel
          title="Tuning"
          intro="The delivery system decides which settings apply. A new tuning retunes the adapter; streams keep running. Satellite adapters also need the LNB and, behind a switch, the DiSEqC ports."
        >
          <Field node={s.props.tune} bind:value={s.draft.tune} path="tune" label="Delivery system" required />
          {#if satellite && !isSatip}
            <Field node={s.props.lnb} bind:value={s.draft.lnb} path="lnb" label="LNB (default: universal)" />
            <Field node={s.props.diseqc} bind:value={s.draft.diseqc} path="diseqc" label="DiSEqC switches" />
          {/if}
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(tuningBody)}
        {:else if tab === 'services'}
      {#if detail && status}
      <section class="panel" aria-label="Services of the transponder">
        <div class="panel-head">
          Services on {detail.tune}
          <span class="t-small num">
            {#if detail.services.transport_stream_id != null}TSID {detail.services.transport_stream_id}{/if}
            {#if detail.services.original_network_id != null}, ONID {detail.services.original_network_id}{/if}
          </span>
        </div>
        <div class="scroll">
          <table class="tbl" data-table="services">
            <thead>
              <tr><th class="r">Program</th><th>Name</th><th>Provider</th><th>Type</th><th>Access</th><th>Streams</th><th class="r">PMT PID</th><th></th></tr>
            </thead>
            <tbody>
              {#each services as s (s.pnr)}
                {@const used = streamsOfPnr(s.pnr)}
                <tr>
                  <td class="r num">{s.pnr}</td>
                  <td class="svc-name">{s.name ?? `Service ${s.pnr}`}</td>
                  <td>{s.provider ?? '-'}</td>
                  <td>{serviceTypeLabel(s.service_type)}</td>
                  <td>
                    {#if s.scrambled}
                      <span class="scr"><Icon name="lock" size={14} /> Scrambled</span>
                      {#if s.ca_system_ids.length > 0}<div class="t-small num mono">CAID {s.ca_system_ids.map((c) => hex(c)).join(', ')}</div>{/if}
                    {:else}
                      <span class="fta"><Icon name="unlock" size={14} /> Free</span>
                    {/if}
                  </td>
                  <td class="num t-small">{elementary(s)}</td>
                  <td class="r num mono">{hex(s.pmt_pid)}</td>
                  <td class="r">
                    {#if used.length > 0}
                      <span class="t-small">In use by <a href={streamHref(used[0].stream)}>{used[0].stream}</a>{used.length > 1 ? ` +${used.length - 1}` : ''}</span>
                    {:else if live.canEditConfig}
                      <button type="button" class="btn small" onclick={() => createStream(s)}>Create stream</button>
                    {/if}
                  </td>
                </tr>
              {:else}
                <tr>
                  <td colspan="8" class="emptycell">
                    {status.state === 'locked'
                      ? 'The tables have not arrived yet. The list fills in within a few seconds.'
                      : 'No services yet. The list fills in once the adapter has lock and the tables arrived.'}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
      {#if services.length > 0}
        <p class="t-small note">Names and providers come from the broadcast. They are shown as received.</p>
      {/if}
      {/if}
    {:else if tab === 'filters'}
      {#if detail && status}
        <section class="panel" aria-label="Demux filters">
        <div class="panel-head">
          Demux filters
          <span class="t-small">Config: PID filter {cfg.pid_filter ?? 'auto'}</span>
        </div>
        <div class="state-body">
          <p class="lede">{filterExplain}</p>
          {#if pids.length > 0}
            <ul class="pids" aria-label="Filtered PIDs">
              {#each pids as p (p)}
                <li class="mono"><span>{hex(p)}</span> <span class="t-small">{p}</span></li>
              {/each}
            </ul>
          {/if}
          <h3 class="sub">Streams that decide the filters</h3>
          {#if uses.length === 0}
            <p class="t-small">No streams.</p>
          {:else}
            <ul class="uses">
              {#each uses as u (u.stream + u.input)}
                <li><a href={streamHref(u.stream)}>{u.streamName}</a> <span class="t-small">input {u.input}, {u.pnr !== null ? `program ${u.pnr}` : 'whole transponder'}</span></li>
              {/each}
            </ul>
          {/if}
        </div>
      </section>
      {/if}
      {#snippet filtersBody()}
        <SettingsPanel title="Reception" intro="How the adapter waits for lock and how it filters the transport stream.">
          <div class="fgrid">
            <Field node={s.props.pid_filter} bind:value={s.draft.pid_filter} path="pid_filter" label="PID filtering" />
            <Field node={s.props.max_filters} bind:value={s.draft.max_filters} path="max_filters" />
            <Field node={s.props.lock_timeout_s} bind:value={s.draft.lock_timeout_s} path="lock_timeout_s" />
            <Field node={s.props.relock_grace_s} bind:value={s.draft.relock_grace_s} path="relock_grace_s" />
            <Field node={s.props.no_data_restart_s} bind:value={s.draft.no_data_restart_s} path="no_data_restart_s" />
            <Field node={s.props.dvr_buffer_kb} bind:value={s.draft.dvr_buffer_kb} path="dvr_buffer_kb" />
          </div>
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(filtersBody)}
    {:else if tab === 'ci'}
      {#if detail && status}
        {#if status.ci}
        {@const ci = status.ci}
        <section class="panel" aria-label="CI module">
          <div class="panel-head">
            CI module
            <span class="tag" class:ok={ci.state === 'ready'} class:bad={ci.state === 'error'}>{CI_STATE[ci.state]}</span>
          </div>
          <div class="state-body">
            {#if ci.error}<p class="err">{ci.error}</p>{/if}
            <dl class="facts">
              <div><dt>Module</dt><dd>{ci.module ?? '-'}</dd></div>
              <div><dt>CA systems</dt><dd class="mono">{ci.caids.length ? ci.caids.join(', ') : '-'}</dd></div>
              <div><dt>ca_pmt sent</dt><dd class="num">{int(ci.ca_pmts)}</dd></div>
              <div><dt>Slot resets</dt><dd class="num" class:warn={ci.resets > 0}>{int(ci.resets)}</dd></div>
              <div><dt>Date-time answers</dt><dd class="num">{int(ci.date_times)}</dd></div>
              <div><dt>Menus closed</dt><dd class="num">{int(ci.mmi_closed)}</dd></div>
            </dl>
            {#if ci.programs.length === 0}
              <p class="t-small">No running stream wants a program of this adapter descrambled by the module.</p>
            {:else}
              <table class="tbl">
                <thead><tr><th>Program</th><th>State</th></tr></thead>
                <tbody>
                  {#each ci.programs as p (p.pnr)}
                    <tr>
                      <td class="num">{p.pnr}</td>
                      <td><span class="tag" class:ok={p.state === 'descrambling'} class:bad={p.state === 'ci_limit'}>{CI_PROGRAM[p.state]}</span></td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            {/if}
          </div>
        </section>
      {/if}
      {/if}
      {#snippet ciBody()}
        <SettingsPanel title="Descrambling" intro="Default descrambling for the inputs of this adapter that have none of their own.">
          <Field node={s.props.descramble} bind:value={s.draft.descramble} path="descramble" label="Default descrambling" follow={followLabel(live.configRaw)} />
        </SettingsPanel>
        <SettingsPanel title="CI slot" intro="A CAM in the CI slot of this card, with its own settings.">
          <Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CAM in the CI slot" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(ciBody)}
    {:else if tab === 'events'}
      <section class="panel" aria-label="Events">
        <div class="panel-head">Events</div>
        {#if events.length === 0}
          <p class="pad t-small">No events since gammity started.</p>
        {:else}
          <table class="tbl" data-table="events">
            <thead><tr><th>Time</th><th>Event</th><th>Detail</th></tr></thead>
            <tbody>
              {#each events as e (e.seq)}
                <tr>
                  <td class="num" title={dateTime(e.time_ms)}>{clock(e.time_ms)}</td>
                  <td class:bad={eventBad(e)}>{eventText[e.kind] ?? e.kind}</td>
                  <td class="t-small">{e.reason ?? ''}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      </section>
    {:else if tab === 'advanced'}
      {#snippet advancedBody()}
        <AdvancedJson {s} />
        <p class="t-small">Changes here join the unsaved changes of the other tabs. To change the whole config, use Settings, Raw JSON.</p>
      {/snippet}
      {@render settingsOnly(advancedBody)}
    {/if}

    {#if settingsTab}<EditBar {s} />{/if}
  {/if}
</div>

<style>
  .context {
    margin: 4px 0 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 10px;
    color: var(--muted);
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .btn.disabled {
    pointer-events: none;
    opacity: 0.5;
  }
  .box {
    padding: 16px;
  }
  .box.bad {
    color: var(--alarm);
  }
  .box.muted {
    color: var(--muted);
  }
  .state-body {
    padding: 14px 16px 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
  }
  .advice {
    margin: 0;
    color: var(--muted);
  }
  .advice.bad {
    color: var(--ink);
  }
  .meters {
    display: flex;
    flex-wrap: wrap;
    gap: 14px 36px;
  }
  .big {
    font-size: 22px;
    font-weight: 600;
    font-family: var(--font-display);
  }
  .bits {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 14px;
  }
  .bit {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
    font-size: 13px;
  }
  .bit.on {
    color: var(--onair);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
    gap: 10px 20px;
    margin: 0;
  }
  .facts dt {
    font-size: 12px;
    color: var(--muted);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(360px, 1fr));
    gap: 16px;
  }
  .cbody {
    padding: 12px 16px 10px;
  }
  .pad {
    margin: 0;
    padding: 14px 16px;
  }
  .scroll {
    overflow-x: auto;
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
  .fta {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
  }
  .emptycell {
    padding: 36px 16px;
    text-align: center;
    color: var(--muted);
  }
  .note {
    margin: 0;
    padding: 9px 12px;
    border: 1px solid color-mix(in srgb, var(--caution) 50%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 8%, var(--surface));
    font-size: 13.5px;
  }
  .lede {
    margin: 0;
  }
  .pids {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .pids li {
    display: inline-flex;
    gap: 6px;
    align-items: baseline;
    border: 1px solid var(--line);
    background: var(--surface-2);
    border-radius: 4px;
    padding: 2px 8px;
  }
  .sub {
    font-size: 14px;
    font-weight: 600;
  }
  .uses {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .bad {
    color: var(--alarm);
  }
  .warn {
    color: var(--caution);
  }
  .muted {
    color: var(--muted);
  }
  .intro {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .f label {
    font-size: 13px;
    font-weight: 500;
  }
  .hint {
    margin: 0;
    color: var(--muted);
    font-size: 12.5px;
  }
  .aside {
    margin-left: auto;
  }
</style>
