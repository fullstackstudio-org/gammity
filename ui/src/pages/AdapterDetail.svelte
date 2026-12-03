<script lang="ts">
  // One DVB adapter. Overview: state and signal now, the history of C/N and BER (only once the card
  // has had lock), the streams that read from it, and its name and device. Tuning: frequency, symbol
  // rate and modulation (and the LNB preset and the DiSEqC ports), with every other setting of the
  // card under Advanced. Services: the services of the transponder. Everything live arrives over
  // the WebSocket topic `adapter:<id>`; the first REST read only makes the page show something
  // before the first message and tells a missing adapter from a quiet one.
  import { onDestroy, onMount, untrack } from 'svelte';
  import type { AdapterDetail, AdapterDevice, AdapterEventInfo, AdapterService } from '../lib/api-types';
  import {
    causeOf,
    everLocked,
    isSatellite,
    serviceTypeLabel,
    slug,
    systemLabel,
    tuneParts,
    usesOf,
  } from '../lib/adapters';
  import { adapterTitle, nextTrend, type Trend } from '../lib/adaptersignal';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, clock, dateTime, duration, hex, int } from '../lib/format';
  import { uniqueId } from '../lib/ids';
  import { hasValue } from '../lib/streamkeys';
  import { live } from '../lib/live.svelte';
  import { followLabel } from '../lib/descramble';
  import { openNewStream, setPrefill } from '../lib/prefill';
  import { adapterHref, adapterScanHref, adapterTabs, router, streamHref, type AdapterTab } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import AdapterCreateForm from '../lib/components/AdapterCreateForm.svelte';
  import AdapterDelete from '../lib/components/AdapterDelete.svelte';
  import AdapterFigures from '../lib/components/AdapterFigures.svelte';
  import AdapterHeader from '../lib/components/AdapterHeader.svelte';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import AdapterStreams from '../lib/components/AdapterStreams.svelte';
  import DeviceIdentity from '../lib/components/DeviceIdentity.svelte';
  import DevicePicker from '../lib/components/DevicePicker.svelte';
  import FormSection from '../lib/form/FormSection.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import EditBar from '../lib/components/EditBar.svelte';
  import EditNotices from '../lib/components/EditNotices.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import SignalMeter from '../lib/components/SignalMeter.svelte';
  import T2miPanel from '../lib/components/T2miPanel.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import TuneFields from '../lib/components/TuneFields.svelte';
  import { deviceFields, namesDevice } from '../lib/devicepick';
  import { EditSession } from '../lib/editsession.svelte';
  import { adapterKind } from '../lib/editkinds';
  import Field from '../lib/form/Field.svelte';
  import FormScope from '../lib/form/FormScope.svelte';

  let { id: idProp, tab }: { id: string | null; tab: AdapterTab } = $props();

  // svelte-ignore state_referenced_locally
  const creating = idProp === null;
  // svelte-ignore state_referenced_locally
  const id = idProp ?? '';

  /** Filters and Advanced used to be tabs of their own; their settings are under Tuning now. */
  const view = $derived<AdapterTab>(tab === 'filters' || tab === 'advanced' ? 'tuning' : tab);

  let missing = $state(false);
  let failure = $state<string | null>(null);
  let restarting = $state(false);

  // svelte-ignore state_referenced_locally
  const watched = id;
  // `/adapters/devices` is the list of tuners, not an adapter: an id typed or kept in a bookmark
  // that equals a route word has no adapter behind it.
  const RESERVED_IDS = ['devices'];
  const reserved = RESERVED_IDS.includes(watched);
  onMount(() => {
    if (creating) return;
    if (reserved) {
      missing = true;
      return;
    }
    live.watchAdapter(watched);
    void api
      .get<AdapterDetail>(`/adapters/${encodeURIComponent(watched)}`)
      .then((d) => {
        // Anything that is not an adapter (a list, an empty answer) is a missing adapter, not a crash.
        if (!d || Array.isArray(d) || typeof d !== 'object' || !('status' in d)) missing = true;
        else live.seedAdapterDetail(d);
      })
      .catch((e) => {
        if (e instanceof ApiFailure && e.code === 'adapter_not_found') missing = true;
        else failure = errorText(e);
      });
  });
  onDestroy(() => {
    if (!creating && !reserved) live.unwatchAdapter(watched);
  });

  const detail = $derived(live.adapterDetails[id]);
  const samples = $derived(live.adapterSamples[id] ?? []);
  const events = $derived<AdapterEventInfo[]>(live.adapterEvents[id] ?? []);
  const uses = $derived(usesOf(id));
  const status = $derived(detail?.status);
  const signal = $derived(status?.signal ?? null);
  const cause = $derived(status && detail ? causeOf(status, detail.system) : null);
  const runningTune = $derived((detail?.config as { tune?: Record<string, unknown> } | undefined)?.tune);
  // The title is the name the operator gave, else the tuning as it is now. A stored name that only
  // restates an old tuning ("290 MHz") is not a name (see adapterTitle).
  const title = $derived(adapterTitle(detail?.name, tuneParts(runningTune), id));

  // Errors per interval and the bit rate come from the polls, like the rows of the list.
  let trend = $state.raw<Trend | undefined>();
  $effect(() => {
    const sig = status?.signal;
    const bps = status && (status.state === 'locked' || status.state === 'scanning') ? status.bitrate_bps : null;
    if (!sig && bps === null) return;
    const prev = untrack(() => trend);
    trend = nextTrend(prev, sig, bps);
  });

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

  /** Charts of an adapter that never had lock are empty lines: say so once instead (B8). */
  const hadLock = $derived(everLocked(samples, events));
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
      label: snrInDb ? 'C/N (dB)' : 'C/N (%)',
      color: 'var(--series-1)',
      values: samples.map((s) => (snrInDb ? s.snr_db : s.snr_pct) ?? 0),
      area: true,
      format: (v) => (snrInDb ? `${v.toFixed(1)} dB` : `${Math.round(v)}%`),
    },
  ]);
  // Errors: the bit error rate only when it is ever above zero; otherwise the uncorrected blocks per interval.
  const hasBer = $derived(samples.some((s) => (s.ber ?? 0) > 0));
  const berExp = $derived.by(() => {
    const max = Math.max(0, ...samples.map((s) => s.ber ?? 0));
    return max > 0 ? Math.floor(Math.log10(max)) : -6;
  });
  const errSeries = $derived<ChartSeries[]>(
    hasBer
      ? [
          {
            key: 'ber',
            label: `BER (x10^${berExp})`,
            color: 'var(--warn)',
            values: samples.map((s) => (s.ber ?? 0) / Math.pow(10, berExp)),
            format: (v) => `${(v * Math.pow(10, berExp)).toExponential(1)}`,
          },
        ]
      : [
          {
            key: 'unc',
            label: 'Uncorrected',
            color: 'var(--warn)',
            values: samples.map((s) => s.unc ?? 0),
            format: (v) => `${int(v)} per interval`,
          },
        ],
  );
  const rateSeries = $derived<ChartSeries[]>([
    {
      key: 'rate',
      label: 'Bit rate',
      color: 'var(--series-2)',
      values: samples.map((s) => s.bitrate_bps),
      area: true,
      format: (v) => bitrate(v),
    },
  ]);

  // ---- services --------------------------------------------------------------------------

  const services = $derived(detail?.services.services ?? []);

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

  const streamsOfPnr = (pnr: number) => uses.filter((u) => u.pnr === pnr);

  function elementary(s: AdapterService): string {
    const count = (kind: string) => s.streams.filter((e) => e.kind === kind).length;
    const parts: string[] = [];
    if (count('video') > 0) parts.push(`${count('video')} video`);
    if (count('audio') > 0) parts.push(`${count('audio')} audio`);
    return parts.length > 0 ? parts.join(', ') : '';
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

  // ---- settings (the edit session) --------------------------------------------------------

  // svelte-ignore state_referenced_locally
  const s = creating ? new EditSession(adapterKind, 'new') : new EditSession(adapterKind, 'edit', id);
  s.goTab = (t) => {
    // A new adapter is one form: every field it shows is on the page already.
    if (!creating) window.location.hash = adapterHref(id, t as AdapterTab);
  };
  $effect(() => s.syncCtx());

  onMount(() => {
    void s.load();
    // A form with unsaved changes asks before the page is left; moving between the tabs is fine.
    const here = creating ? '#/adapters/+new' : adapterHref(id);
    const stay = (next: string) => next === here || next.startsWith(`${here}/`) || next.startsWith(`${here}?`);
    return router.guardLeave((next) => !s.dirty || stay(next) || window.confirm('Discard your unsaved changes?'));
  });

  const settingsTab = $derived(adapterTabs.find((t) => t.key === view)?.settings === true);
  const isCi = $derived(s.draft?.type === 'ci');
  const isSatip = $derived(s.draft?.type === 'satip');
  const satellite = $derived(isSatellite(s.draft?.tune?.system));
  $effect.pre(() => {
    if (s.draft?.type === 'satip' && !s.draft.satip) s.draft.satip = { host: '' };
  });
  $effect.pre(() => {
    if (s.draft?.type === 'ci' && !s.draft.ci) s.draft.ci = {};
  });

  // The tabs of the plan: Overview, Services, Tuning, CI & descrambling, Events. An external CI
  // adapter has one page of settings and no tuner, services or filters.
  const TAB_ORDER: AdapterTab[] = ['overview', 'services', 'tuning', 'ci', 'events'];
  const tabItems = $derived(
    TAB_ORDER.filter(() => !creating)
      .map((k) => adapterTabs.find((t) => t.key === k)!)
      .filter((t) => (!creating || t.settings) && !(isCi && ['tuning', 'ci', 'services'].includes(t.key)))
      .map((t) => ({
        key: t.key,
        label: t.key === 'ci' ? 'CI & descrambling' : t.label,
        count: t.key === 'services' && services.length > 0 ? services.length : t.key === 'events' && events.length > 0 ? events.length : undefined,
        // Filters and Advanced settings live under Tuning now.
        dirty: t.key === 'tuning' ? s.dirtyTabs.has('tuning') || s.dirtyTabs.has('filters') || s.dirtyTabs.has('advanced') : s.dirtyTabs.has(t.key),
        problems: t.key === 'tuning' ? s.problemsIn('tuning') + s.problemsIn('filters') : s.problemsIn(t.key),
      })),
  );

  // ---- hardware ---------------------------------------------------------------------------

  /** The tuners of this machine; null until read. */
  let found = $state.raw<AdapterDevice[] | null>(null);
  let devicesFailure = $state<string | null>(null);
  let readingDevices = $state(false);
  async function readDevices() {
    readingDevices = true;
    devicesFailure = null;
    try {
      found = await api.get<AdapterDevice[]>('/adapters/devices');
    } catch (e) {
      devicesFailure = errorText(e);
      found = found ?? [];
    } finally {
      readingDevices = false;
    }
  }
  onMount(() => void readDevices());
  const devices = $derived(found ?? []);
  const picked = $derived(
    devices.find((d) =>
      namesDevice(
        {
          adapter: s.draft?.adapter as number | undefined,
          frontend: s.draft?.frontend as number | undefined,
          device_path: s.draft?.device_path as string | undefined,
          device_index: s.draft?.device_index as number | undefined,
        },
        d,
      ),
    ),
  );
  const deviceKey = $derived(picked ? `${picked.adapter}/${picked.frontend}` : '');

  const KINDS: [string, string][] = [
    ['linux', 'Local tuner (Linux DVB)'],
    ['ci', 'CI module'],
    ['satip', 'SAT>IP'],
  ];
  function pickKind(v: string) {
    s.draft.type = v === 'linux' && s.baseObj.type === undefined ? undefined : v;
  }

  function pickDevice(d: AdapterDevice) {
    const f = deviceFields(d);
    s.draft.adapter = f.adapter;
    s.draft.frontend = f.frontend;
    s.draft.device_path = f.device_path;
    s.draft.device_index = f.device_index;
  }

  let deleter = $state<AdapterDelete | undefined>();

  // ---- tuning: key settings ---------------------------------------------------------------

  const tuneIssues = $derived(s.shown.filter((i) => i.path === 'tune' || i.path.startsWith('tune.')));
  const tuneSystems = $derived(isSatip ? undefined : picked?.systems);
  /** What the tuner does with the tuning on screen: tuned and locked now, or not yet. */
  const TUNE_COMPARE = ['system', 'frequency_mhz', 'polarization', 'symbol_rate', 'modulation', 'bandwidth_mhz', 'plp_id'];
  const sameTune = (a: Record<string, unknown> | undefined, b: Record<string, unknown> | undefined) =>
    TUNE_COMPARE.every((k) => (a?.[k] ?? null) === (b?.[k] ?? null));
  const tuneHint = $derived.by(() => {
    if (!status || !runningTune || !s.draft?.tune) return null;
    const mhz = typeof runningTune.frequency_mhz === 'number' ? `${runningTune.frequency_mhz} MHz` : 'the transponder';
    if (!sameTune(runningTune, s.draft.tune)) return { tone: 'warn', text: `The adapter is tuned to ${mhz} now. Saving retunes it.` };
    if (status.state === 'locked') return { tone: 'ok', text: `Tuned and locked at ${mhz}.` };
    if (status.state === 'disabled') return { tone: 'muted', text: 'This adapter is turned off.' };
    return { tone: 'warn', text: `Tuned to ${mhz}, not locked yet.` };
  });
  const TUNE_KEYS = ['frequency_mhz', 'polarization', 'symbol_rate', 'modulation', 'bandwidth_mhz', 'plp_id'];

  const lnbPreset = $derived<string>(s.draft?.lnb?.unicable ? 'unicable' : (s.draft?.lnb?.type ?? 'universal'));

  function setLnb(e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    const next: Record<string, unknown> = { ...(s.draft.lnb ?? {}), type: v };
    if (v === 'single') {
      if (typeof next.lof1 !== 'number') next.lof1 = 9750;
    } else delete next.lof1;
    // An untouched universal LNB stays unset: it is the default and would only add noise to the diff.
    s.draft.lnb = v === 'universal' && Object.keys(next).length === 1 && s.baseObj.lnb === undefined ? undefined : next;
  }

  function setLo(e: Event) {
    const v = (e.currentTarget as HTMLInputElement).value.trim();
    s.draft.lnb = { ...(s.draft.lnb ?? { type: 'single' }), lof1: v === '' ? undefined : Number(v) };
  }

  function setPort(key: 'committed' | 'uncommitted', e: Event) {
    const v = (e.currentTarget as HTMLSelectElement).value;
    const next: Record<string, unknown> = { ...(s.draft.diseqc ?? {}) };
    if (v === '') delete next[key];
    else next[key] = Number(v);
    s.draft.diseqc = Object.keys(next).length === 0 ? undefined : next;
  }

  function setOrder(e: Event) {
    s.draft.diseqc = { ...(s.draft.diseqc ?? {}), order: (e.currentTarget as HTMLSelectElement).value };
  }

  const RECEPTION_KEYS = ['pid_filter', 'max_filters', 'lock_timeout_s', 'relock_grace_s', 'no_data_restart_s', 'dvr_buffer_kb'];
  /** How many of these settings hold a value (shown on a closed "More options"). */
  const countSet = (keys: string[]) => keys.filter((k) => hasValue(s.draft?.[k])).length;
  /** Problems in these settings (they open "More options"). */
  const problems = (...keys: string[]) => keys.reduce((n, k) => n + (s.ctx?.under(k) ?? 0), 0);
</script>

{#snippet lead()}
  {#if creating}
    <p class="context">Add a DVB adapter to the config file.</p>
  {:else}
    <AdapterHeader {id} {detail} {restarting} onrestart={() => void restart()} ondelete={() => deleter?.start()} />
  {/if}
{/snippet}

{#snippet pageTabs()}
  <Tabs items={tabItems} current={view} href={(key) => adapterHref(id, key)} label="Adapter sections" />
{/snippet}

<!-- A new adapter is one form without tabs. -->
<PageHeader
  plain
  crumbs={[{ label: 'DVB', href: '#/adapters' }, { label: creating ? 'New adapter' : title }]}
  {lead}
  tabs={creating || missing ? undefined : pageTabs}
/>

<div class="pg" class:stale={live.stale}>
  {#if missing || s.missing}
    <EmptyState art="not-found" title="This adapter does not exist." text="It may have been removed from the config, or the address is wrong.">
      <a class="btn" href="#/adapters">Back to the adapters</a>
    </EmptyState>
  {:else if !creating && failure && !detail}
    <p class="fail">Could not read the adapter: {failure}</p>
  {:else if !creating && (!detail || !status)}
    <p class="quiet" aria-busy="true">Loading the adapter.</p>
  {:else if creating && !s.editable}
    <EditNotices {s} />
    <p class="quiet">Adapters are added by an administrator.</p>
  {:else}
    {#if settingsTab || creating}<EditNotices {s} />{/if}

    {#snippet settingsOnly(body: import('svelte').Snippet)}
      {#if s.failure}
        <p class="fail">Could not open the settings: {s.failure}</p>
      {:else if !s.ctx || !s.loaded}
        <p class="quiet" aria-busy="true">Loading the settings.</p>
      {:else}
        <FormScope ctx={s.ctx}>{@render body()}</FormScope>
      {/if}
    {/snippet}

    {#snippet ciModule()}
      {#if status?.ci}
        {@const ci = status.ci}
        <section class="block" aria-label="CI module">
          <h2>
            CI module
            <span class="tag" class:ok={ci.state === 'ready'} class:bad={ci.state === 'error'}>{CI_STATE[ci.state]}</span>
          </h2>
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
        </section>
      {/if}
    {/snippet}

    {#if creating}
      {#snippet createBody()}
        <AdapterCreateForm {s} devices={found} failure={devicesFailure} reading={readingDevices} onreload={() => void readDevices()} />
      {/snippet}
      {@render settingsOnly(createBody)}
    {:else if view === 'overview'}
      {#if detail && status}
        {#if cause}<p class="cause">{cause}</p>{/if}
        <AdapterFigures {status} system={detail.system} {samples} {trend} now={live.now} />
        {#if status.unicable}
          {@const uni = status.unicable}
          <dl class="facts" aria-label="Unicable">
            <div><dt>Unicable</dt><dd class="num">{uni.version === 2 ? 'II (EN 50607)' : 'I (EN 50494)'}</dd></div>
            <div><dt>User band (SCR)</dt><dd class="num">{uni.scr}</dd></div>
            <div><dt>User band frequency</dt><dd class="num">{uni.user_band_mhz} MHz</dd></div>
            <div><dt>Last command</dt><dd class="mono">{uni.last_command ?? 'none yet'}</dd></div>
          </dl>
        {/if}

        {#if hadLock}
          <section class="signalhist" aria-label="Signal history">
            <h2>Signal, last 5 minutes</h2>
            <div class="charts">
              <div class="chart" role="group" aria-label="C/N, last five minutes">
                <h3>Carrier to noise{snrInDb ? ', dB' : ', %'}</h3>
                <Chart {times} series={snrSeries} {domain} height={150} left={{ kind: 'count', minTop: snrInDb ? 20 : 100 }} label="SNR of the last five minutes" empty="No signal readings yet." />
              </div>
              <div class="chart" role="group" aria-label="Errors, last five minutes">
                <h3>{hasBer ? `Bit error rate, x10^${berExp}` : 'Uncorrected blocks per interval'}</h3>
                <Chart {times} series={errSeries} {domain} height={150} left={{ kind: 'count', minTop: 4 }} label={hasBer ? 'Bit error rate of the last five minutes' : 'Uncorrected blocks of the last five minutes'} empty="No signal readings yet." />
              </div>
              <div class="chart" role="group" aria-label="Bit rate, last five minutes">
                <h3>Bit rate</h3>
                <Chart {times} series={rateSeries} {domain} height={150} left={{ kind: 'rate', minTop: 1 }} label="Bit rate of the last five minutes" empty="No data yet." />
              </div>
            </div>
          </section>
        {:else}
          <p class="quiet">No lock yet. Charts appear once the card locks.</p>
        {/if}

        {#if status.t2mi}<T2miPanel t2mi={status.t2mi} subject="adapter {id}" />{/if}
        {@render ciModule()}

        <AdapterStreams {id} {uses} {services} />
      {/if}

      {#snippet overviewSettings()}
        <div class="fs-list">
          <FormSection
            title="General"
            intro="The name of this adapter, what kind of adapter it is, and whether gammity keeps it tuned."
          >
            <div class="fs-grid">
              <div data-setting="id"><Field node={s.props.id} bind:value={s.draft.id} path="id" required /></div>
              <div data-setting="name"><Field node={s.props.name} bind:value={s.draft.name} path="name" /></div>
              <div data-setting="type" class="f wide">
                <span class="t-label" id="kind-l">Kind of adapter</span>
                <div class="seg" role="group" aria-labelledby="kind-l">
                  {#each KINDS as [v, label] (v)}
                    <button type="button" disabled={s.saving || !s.editable} aria-pressed={(s.draft.type ?? 'linux') === v} onclick={() => pickKind(v)}>{label}</button>
                  {/each}
                </div>
              </div>
              <div data-setting="enabled"><Field node={s.props.enabled} bind:value={s.draft.enabled} path="enabled" /></div>
            </div>
            {#if s.renamed}
              <p class="note">
                Saving renames this adapter to <strong class="mono">{s.mine.id}</strong>. The adapter retunes under the new id; the
                inputs and EPG sources that name it are updated in the same change.
              </p>
            {/if}
            {#if isCi}
              <p class="intro">An external CI card: the multiplex is written through the card and read back descrambled. It needs no tuner.</p>
              <div class="fs-grid">
                <div data-setting="multiplex"><Field node={s.props.multiplex} bind:value={s.draft.multiplex} path="multiplex" required label="Multiplex to descramble" /></div>
                <div data-setting="bitrate_mbps"><Field node={s.props.bitrate_mbps} bind:value={s.draft.bitrate_mbps} path="bitrate_mbps" /></div>
                <div data-setting="adapter"><Field node={s.props.adapter} bind:value={s.draft.adapter} path="adapter" label="DVB adapter number" /></div>
              </div>
              <div data-setting="ci"><Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CI card" required /></div>
            {/if}
          </FormSection>

          {#if !isCi}
            <FormSection
              title="Hardware"
              intro={isSatip ? 'The SAT>IP server on the network that this adapter takes its frontend from.' : 'The tuner on this machine that this adapter uses. Picking a device fills in its numbers.'}
              moreChanged={countSet(['adapter', 'frontend', 'device_path', 'device_index'])}
              moreProblems={problems('adapter', 'frontend', 'device_path', 'device_index')}
              moreKey="adapter-hardware"
              more={deviceNumbers}
            >
              {#if isSatip}
                <p class="intro">The server drives the LNB and the switches; gammity only asks for the transponder, so the LNB and DiSEqC settings do not apply. Not yet tested against real SAT>IP hardware.</p>
                <div data-setting="satip"><Field node={s.props.satip} bind:value={s.draft.satip} path="satip" label="SAT>IP server" required /></div>
              {:else if !s.ctx?.plain}
                <DevicePicker {devices} {picked} self={id} disabled={s.saving || !s.editable} reading={readingDevices} onpick={pickDevice} onreload={() => void readDevices()} />
                {#if picked && !picked.accessible}
                  <p class="err">{picked.access_error ?? 'The device cannot be opened.'} Add the service user to the video group (see docs/dvb.md).</p>
                {:else if picked && !picked.systems.some((x) => s.draft?.tune?.system === x || (x.startsWith('dvbc') && s.draft?.tune?.system === 'dvbc'))}
                  <p class="err">This device supports {picked.systems.map(systemLabel).join(', ')}, not {systemLabel(s.draft?.tune?.system ?? '')}.</p>
                {:else if picked && picked.used_by && picked.used_by !== id}
                  <p class="err">Adapter {picked.used_by} already uses this device.</p>
                {:else if picked && (picked.held_by ?? []).length > 0}
                  <p class="err">Another program holds this device open: {(picked.held_by ?? []).join(', ')}.</p>
                {/if}
                {#if picked && (picked.also_wanted_by ?? []).length > 0}
                  <p class="err">Also named by {(picked.also_wanted_by ?? []).join(', ')}: only one adapter can have a tuner.</p>
                {/if}
              {/if}
            </FormSection>

            {#if s.draft.tune}
              <FormSection
                title="Tuning"
                intro={isSatip ? 'The transponder to ask the server for.' : 'The transponder this adapter tunes to.'}
                moreChanged={countSet(['diseqc'])}
                moreProblems={problems('tune', 'lnb', 'diseqc')}
                moreKey="adapter-tune"
                more={tuneMore}
              >
                <TuneFields stack bind:tune={s.draft.tune} systems={tuneSystems} disabled={s.saving || !s.editable} issues={tuneIssues} showPlp={false} />
                {#if satellite && !isSatip}
                  <div class="fs-grid">
                    <div class="f">
                      <label for="lnb-preset">LNB</label>
                      <select id="lnb-preset" class="field" disabled={s.saving || !s.editable || lnbPreset === 'unicable'} value={lnbPreset} onchange={setLnb}>
                        <option value="universal">Universal Ku (9750 / 10600 MHz)</option>
                        <option value="single">Single band (one oscillator)</option>
                        <option value="c_band">C-band (5150 MHz)</option>
                        {#if lnbPreset === 'unicable'}<option value="unicable">Unicable (set under More options)</option>{/if}
                      </select>
                    </div>
                    {#if lnbPreset === 'single'}
                      <div class="f">
                        <label for="lnb-lo">Local oscillator (MHz)</label>
                        <input id="lnb-lo" class="field num" type="number" step="any" disabled={s.saving || !s.editable} value={s.draft.lnb?.lof1 ?? ''} oninput={setLo} />
                      </div>
                    {/if}
                  </div>
                {/if}
                {#if tuneHint && !creating}
                  <p class="hint {tuneHint.tone}" role="status" data-testid="tune-hint">{tuneHint.text}</p>
                {/if}
              </FormSection>
            {/if}
          {/if}
        </div>
        {#snippet deviceNumbers()}
          <DeviceIdentity {s} {picked} disabled={s.saving || !s.editable} />
        {/snippet}
        {#snippet tuneMore()}
          <div class="stack">
            {#if satellite && !isSatip}
              <div class="fs-grid">
                <div class="f">
                  <label for="dq-committed">DiSEqC committed port</label>
                  <select id="dq-committed" class="field" disabled={s.saving || !s.editable} value={s.draft.diseqc?.committed === undefined ? '' : String(s.draft.diseqc.committed)} onchange={(e) => setPort('committed', e)}>
                    <option value="">None</option>
                    {#each [1, 2, 3, 4] as n (n)}<option value={String(n)}>Port {n}</option>{/each}
                  </select>
                </div>
                <div class="f">
                  <label for="dq-uncommitted">DiSEqC uncommitted port</label>
                  <select id="dq-uncommitted" class="field" disabled={s.saving || !s.editable} value={s.draft.diseqc?.uncommitted === undefined ? '' : String(s.draft.diseqc.uncommitted)} onchange={(e) => setPort('uncommitted', e)}>
                    <option value="">None</option>
                    {#each Array.from({ length: 16 }, (_, i) => i + 1) as n (n)}<option value={String(n)}>Port {n}</option>{/each}
                  </select>
                </div>
                {#if s.draft.diseqc?.committed !== undefined && s.draft.diseqc?.uncommitted !== undefined}
                  <div class="f">
                    <span class="t-label" id="dq-order-l">Order</span>
                    <div class="seg" id="dq-order" role="group" aria-labelledby="dq-order-l">
                      {#each [['committed_first', 'Committed first'], ['uncommitted_first', 'Uncommitted first']] as [v, t] (v)}
                        <button type="button" disabled={s.saving || !s.editable} aria-pressed={(s.draft.diseqc.order ?? 'uncommitted_first') === v} onclick={() => setOrder({ currentTarget: { value: v } } as unknown as Event)}>{t}</button>
                      {/each}
                    </div>
                  </div>
                {/if}
              </div>
              <div data-setting="lnb"><Field node={s.props.lnb} bind:value={s.draft.lnb} path="lnb" label="LNB (all settings)" /></div>
              <div data-setting="diseqc"><Field node={s.props.diseqc} bind:value={s.draft.diseqc} path="diseqc" label="DiSEqC switches (all settings)" /></div>
            {/if}
            <div data-setting="tune"><Field node={s.props.tune} bind:value={s.draft.tune} path="tune" label="Tuning" bare skip={TUNE_KEYS.filter((k) => k !== 'plp_id')} /></div>
          </div>
        {/snippet}
      {/snippet}
      {@render settingsOnly(overviewSettings)}
    {:else if view === 'tuning'}
      {#if detail && status}
        <section class="status now" aria-label="Signal now">
          <div class="srow">
            <AdapterStateMark state={status.state} />
            {#if status.state !== 'disabled'}<span class="t-small num">for {duration(Math.max(0, (live.now - status.since_ms) / 1000))}</span>{/if}
          </div>
          {#if cause}<p class="cause">{cause}</p>{/if}
          {#if signal}<SignalMeter {signal} system={detail.system} />{/if}
        </section>
      {/if}
      {#snippet tuningBody()}
        <div class="fs-list">
          {#if !isSatip}
            <FormSection
              title="Reception"
              intro="How the card filters PIDs, and when gammity retunes after the signal is lost. The defaults suit almost every card."
              moreChanged={countSet(RECEPTION_KEYS.filter((k) => k !== 'pid_filter'))}
              moreProblems={problems(...RECEPTION_KEYS.filter((k) => k !== 'pid_filter'))}
              moreKey="adapter-reception"
              more={receptionMore}
            >
              <div class="fs-grid">
                <div data-setting="pid_filter"><Field node={s.props.pid_filter} bind:value={s.draft.pid_filter} path="pid_filter" label="PID filtering" /></div>
              </div>
            </FormSection>

            <FormSection title="T2-MI" intro="For a transponder that carries a T2-MI feed: take the inner stream of one PLP out of it. Not verified on real hardware.">
              <div data-setting="t2mi"><Field node={s.props.t2mi} bind:value={s.draft.t2mi} path="t2mi" label="T2-MI decapsulation" /></div>
            </FormSection>
          {/if}

          {#if detail && status}
            <FormSection title="Demux filters now" intro={filterExplain}>
              {#if pids.length > 0}
                <ul class="pids" aria-label="Filtered PIDs">
                  {#each pids as p (p)}
                    <li class="mono"><span>{hex(p)}</span> <span class="t-small">{p}</span></li>
                  {/each}
                </ul>
              {:else}
                <p class="t-small">No PID filters are set now.</p>
              {/if}
            </FormSection>
          {/if}
        </div>
        {#snippet receptionMore()}
          <div class="fs-grid">
            <div data-setting="max_filters"><Field node={s.props.max_filters} bind:value={s.draft.max_filters} path="max_filters" /></div>
            <div data-setting="lock_timeout_s"><Field node={s.props.lock_timeout_s} bind:value={s.draft.lock_timeout_s} path="lock_timeout_s" /></div>
            <div data-setting="relock_grace_s"><Field node={s.props.relock_grace_s} bind:value={s.draft.relock_grace_s} path="relock_grace_s" /></div>
            <div data-setting="no_data_restart_s"><Field node={s.props.no_data_restart_s} bind:value={s.draft.no_data_restart_s} path="no_data_restart_s" /></div>
            <div data-setting="dvr_buffer_kb"><Field node={s.props.dvr_buffer_kb} bind:value={s.draft.dvr_buffer_kb} path="dvr_buffer_kb" /></div>
          </div>
        {/snippet}
      {/snippet}
      {@render settingsOnly(tuningBody)}
    {:else if view === 'services'}
      {#if detail && status}
        <section class="block" aria-label="Services of the transponder">
          <div class="bhead">
            <h2>
              Services on <span class="num">{detail.tune}</span>
              {#if detail.services.transport_stream_id != null || detail.services.original_network_id != null}
                <span class="t-small num">
                  {#if detail.services.transport_stream_id != null}TSID {detail.services.transport_stream_id}{/if}{#if detail.services.original_network_id != null}, ONID {detail.services.original_network_id}{/if}
                </span>
              {/if}
            </h2>
            {#if auth.canAdmin}<a class="btn small" href={adapterScanHref(id)}><Icon name="search" size={14} /> Scan again</a>{/if}
          </div>
          {#if services.length === 0}
            <EmptyState
              art="adapters"
              title={status.state === 'locked' ? 'The tables have not arrived yet.' : 'No services yet.'}
              text={status.state === 'locked' ? 'The list fills in within a few seconds.' : 'The list fills in once the adapter has lock and the tables arrived.'}
            />
          {:else}
            <div class="scroll">
              <table class="tbl" data-table="services">
                <thead>
                  <tr><th class="r">Program</th><th>Name</th><th>Type</th><th>Access</th><th>Used by</th><th></th></tr>
                </thead>
                <tbody>
                  {#each services as svc (svc.pnr)}
                    {@const used = streamsOfPnr(svc.pnr)}
                    <tr>
                      <td class="r num">{svc.pnr}</td>
                      <td>
                        <span class="svc-name">{svc.name ?? `Service ${svc.pnr}`}</span>
                        <div class="t-small">
                          {#if svc.provider}<span>{svc.provider}</span>{/if}
                          {#if elementary(svc)}<span class="num">{elementary(svc)}</span>{/if}
                        </div>
                      </td>
                      <td>{serviceTypeLabel(svc.service_type)}</td>
                      <td>
                        {#if svc.scrambled}
                          <span class="scr"><Icon name="lock" size={14} /> Scrambled</span>
                          {#if svc.ca_system_ids.length > 0}<div class="t-small mono">CAID {svc.ca_system_ids.map((c) => hex(c)).join(', ')}</div>{/if}
                        {:else}
                          <span class="fta">Free to air</span>
                        {/if}
                      </td>
                      <td>
                        {#if used.length > 0}
                          <a href={streamHref(used[0].stream)}>{used[0].stream}</a>{#if used.length > 1}<span class="t-small"> +{used.length - 1}</span>{/if}
                        {:else}
                          <span class="t-small">Free</span>
                        {/if}
                      </td>
                      <td class="r">
                        {#if used.length === 0 && live.canEditConfig}
                          <button type="button" class="btn small" onclick={() => createStream(svc)}>Create stream</button>
                        {/if}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            <p class="t-small">Names and providers come from the broadcast. They are shown as received.</p>
          {/if}
        </section>
      {/if}
    {:else if view === 'ci'}
      {#if detail && status}{@render ciModule()}{/if}
      {#snippet ciBody()}
        <div class="fs-list">
          <FormSection title="Descrambling" intro="The default for the inputs of this adapter that set none of their own.">
            <div data-setting="descramble"><Field node={s.props.descramble} bind:value={s.draft.descramble} path="descramble" label="Default descrambling" follow={followLabel(live.configRaw)} /></div>
          </FormSection>
          <FormSection title="CI slot" intro="A CAM in the CI slot of this card, with its own settings.">
            <div data-setting="ci"><Field node={s.props.ci} bind:value={s.draft.ci} path="ci" label="CAM in the CI slot" /></div>
          </FormSection>
        </div>
      {/snippet}
      {@render settingsOnly(ciBody)}
    {:else if view === 'events'}
      <section class="block" aria-label="Events">
        <h2>Events</h2>
        {#if events.length === 0}
          <p class="t-small">No events since gammity started.</p>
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

    {#if settingsTab || creating}<EditBar {s} />{/if}
  {/if}
</div>

{#if !creating}
  <AdapterDelete bind:this={deleter} {id} name={detail?.name ?? id} ondeleted={() => (window.location.hash = '#/adapters')} />
{/if}

<style>
  .context {
    margin: 4px 0 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 10px;
    color: var(--ink-2);
  }
  .quiet {
    margin: 0;
    color: var(--ink-2);
  }
  .fail,
  .err,
  .cause {
    margin: 0;
    color: var(--alarm);
  }
  .cause {
    font-size: var(--t-meta);
    line-height: 18px;
  }
  h2 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: var(--s-3) var(--s-5);
    margin: 0;
  }
  .facts dt {
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 300px), 1fr));
    gap: var(--s-5);
  }
  .signalhist {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  h3 {
    margin: 0;
    font-size: var(--t-body);
    font-weight: 600;
    color: var(--ink-2);
  }
  .block h2 {
    display: flex;
    align-items: center;
    gap: var(--s-2);
  }
  .hint {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .hint.ok {
    color: var(--onair);
  }
  .hint.warn {
    color: var(--warn);
  }
  .chart {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .bhead {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .scroll {
    overflow-x: auto;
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
  .fta {
    color: var(--ink-2);
  }
  .tag.ok {
    color: var(--onair);
  }
  .tag.bad,
  td.bad {
    color: var(--alarm);
  }
  .warn {
    color: var(--warn);
  }
  td .t-small span + span {
    margin-left: var(--s-2);
  }
  .note {
    margin: 0;
    padding: var(--s-3);
    border-radius: var(--r-control);
    background: var(--warn-tint);
    font-size: var(--t-body);
  }
  .intro {
    margin: 0;
    color: var(--ink-2);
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
    background: var(--paper);
    border-radius: 4px;
    padding: 2px 8px;
  }
  .wide {
    grid-column: 1 / -1;
  }
  .stack {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
  }
  .f label {
    font-size: var(--t-body);
    font-weight: 500;
    line-height: 20px;
    color: var(--ink);
  }
</style>
