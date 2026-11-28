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
  import { setPrefill } from '../lib/prefill';
  import { adapterEditHref, adapterHref, adapterScanHref, adapterTabs, newStreamHref, streamHref, type AdapterTab } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { id, tab }: { id: string; tab: AdapterTab } = $props();

  let missing = $state(false);
  let failure = $state<string | null>(null);
  let restarting = $state(false);

  // svelte-ignore state_referenced_locally
  const watched = id;
  onMount(() => {
    live.watchAdapter(watched);
    void api
      .get<AdapterDetail>(`/adapters/${encodeURIComponent(watched)}`)
      .then((d) => live.seedAdapterDetail(d))
      .catch((e) => {
        if (e instanceof ApiFailure && e.code === 'adapter_not_found') missing = true;
        else failure = errorText(e);
      });
  });
  onDestroy(() => live.unwatchAdapter(watched));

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
</script>

{#snippet crumb()}
  <a class="back" href="#/adapters"><Icon name="back" size={15} /> Back to the adapters</a>
{/snippet}

{#snippet lead()}
  <div class="lead">
    <h1>{detail?.name ?? id}</h1>
    <p class="context">
      <span class="mono">{id}</span>
      {#if detail}
        <span class="tag kind">{systemLabel(detail.system)}</span>
        <span class="num">{detail.tune}</span>
        <span class="mono t-small">{devicePath(detail.adapter, detail.frontend)}</span>
      {/if}
    </p>
  </div>
{/snippet}

<PageHeader {crumb} {lead}>
  {#snippet tabs()}
    <Tabs
      items={adapterTabs.map((t) => ({ ...t, count: t.key === 'services' ? services.length : t.key === 'events' ? events.length : undefined }))}
      current={tab}
      href={(key) => adapterHref(id, key)}
      label="Adapter sections"
    />
  {/snippet}
  {#snippet actions()}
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
        {#if live.canEditConfig}
          <a class="btn" href={adapterEditHref(id)}><Icon name="edit" size={14} /> Edit</a>
        {/if}
      {/if}
    </div>
  {/snippet}
</PageHeader>

<div class="pg" class:stale={live.stale}>
  {#if missing}
    <div class="panel box bad">
      <strong>This adapter is not in the config.</strong>
      It may have been removed. <a href="#/adapters">Go to the adapter list</a>.
    </div>
  {:else if failure && !detail}
    <div class="panel box bad">Could not read the adapter: {failure}</div>
  {:else if !detail || !status}
    <div class="panel box muted" aria-busy="true">Loading the adapter.</div>
  {:else}
    {#if tab === 'overview'}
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
        </div>
      </section>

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
    {:else if tab === 'services'}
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
    {:else if tab === 'filters'}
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
    {:else}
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
    {/if}
  {/if}
</div>

<style>
  .back {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
    text-decoration: none;
  }
  .back:hover {
    color: var(--accent);
  }
  h1 {
    font-size: 26px;
    font-weight: 600;
    line-height: 1.2;
  }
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
</style>
