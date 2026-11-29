<script lang="ts">
  // One stream: its live state and its settings on the same page. The first load of the state
  // comes from `GET /streams/{id}/status`; after that everything is live over the WebSocket: the
  // topic `stream:<id>` brings the detail every second and the PSI/SI trees when they change,
  // `stream.event` the failover events. The settings are edited in place in the tabs, next to
  // the state they belong to (see lib/editsession.svelte.ts); a bar at the bottom collects the
  // unsaved changes of all tabs and saves them in one change. Without an id the page is in
  // create mode and shows the settings tabs only.
  import { onMount } from 'svelte';
  import type { AnalyzerInfo, InputInfo, OutputInfo, RtmpOverview, StreamStatus, SubtitleTrackRow } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, dateTime, duration, int } from '../lib/format';
  import { EditSession } from '../lib/editsession.svelte';
  import { streamKind } from '../lib/editkinds';
  import Field from '../lib/form/Field.svelte';
  import FormScope from '../lib/form/FormScope.svelte';
  import { DETAIL_KEEP, live, OUT_SIDE } from '../lib/live.svelte';
  import { muxHref, newStreamHref, router, streamHref, streamTabs, type StreamTab } from '../lib/router.svelte';
  import { usedIn } from '../lib/muxcfg';
  import { deleteStream, setStreamEnabled, switchReason } from '../lib/streamactions';
  import { toasts } from '../lib/toast.svelte';
  import AdvancedJson from '../lib/components/AdvancedJson.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../lib/components/DescramblePanel.svelte';
  import EditBar from '../lib/components/EditBar.svelte';
  import EditNotices from '../lib/components/EditNotices.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import InputStatus from '../lib/components/InputStatus.svelte';
  import LogView from '../lib/components/LogView.svelte';
  import NowNext from '../lib/components/NowNext.svelte';
  import OutputStatus from '../lib/components/OutputStatus.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PidTable from '../lib/components/PidTable.svelte';
  import AdBreakControl from '../lib/components/AdBreakControl.svelte';
  import Scte35Cues from '../lib/components/Scte35Cues.svelte';
  import PsiTreeView from '../lib/components/PsiTreeView.svelte';
  import PictureControl from '../lib/components/PictureControl.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import ScramblePanel from '../lib/components/ScramblePanel.svelte';
  import QualityPanel from '../lib/components/QualityPanel.svelte';
  import RtmpPanel from '../lib/components/RtmpPanel.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
  import SettingsPanel from '../lib/components/SettingsPanel.svelte';
  import SignalChain from '../lib/components/SignalChain.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import StreamSuggestions from '../lib/components/StreamSuggestions.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { id, tab, from = null }: { id: string | null; tab: StreamTab; from?: string | null } = $props();

  // svelte-ignore state_referenced_locally
  const watched = id;
  const creating = watched === null;

  // ---- settings (the edit session) --------------------------------------------------------

  // svelte-ignore state_referenced_locally
  const s = creating ? new EditSession(streamKind, 'new', null, from) : new EditSession(streamKind, 'edit', watched);
  const goTab = (t: string) => {
    window.location.hash = creating ? newStreamHref(from ?? undefined, t as StreamTab) : streamHref(watched ?? '', t as StreamTab);
  };
  s.goTab = goTab;
  $effect(() => s.syncCtx());

  onMount(() => {
    void s.load();
    // A form with unsaved changes asks before the page is left; moving between the tabs is fine.
    const here = creating ? '#/streams/+new' : streamHref(watched ?? '');
    const stay = (next: string) => next === here || next.startsWith(`${here}/`) || next.startsWith(`${here}?`);
    return router.guardLeave((next) => !s.dirty || stay(next) || window.confirm('Discard your unsaved changes?'));
  });

  /** Settings tabs wait for the stored settings. */
  const settingsTab = $derived(streamTabs.find((t) => t.key === tab)?.settings === true);

  // ---- live state -------------------------------------------------------------------------

  /** The first load over REST; replaced by the live detail as soon as it arrives. */
  let loaded = $state<StreamStatus | null>(null);
  const detail = $derived(watched ? (live.details[watched] ?? loaded) : null);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  let removing = $state(false);
  /** Which analyzer the Analysis tab shows: "out" or an input id. */
  let source = $state('out');
  /** Output bit rates derived from the byte counters of two polls. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(watched ? (live.rows[watched] ?? detail?.summary ?? null) : null);

  // ---- RTMP listener inputs ---------------------------------------------------------------

  /** The RTMP listener inputs of the form, for their publishing panels (a caller input has none). */
  const rtmpInputs = $derived(
    ((s.draft?.inputs as Record<string, unknown>[] | undefined) ?? []).filter(
      (i) => i?.type === 'rtmp' && i?.mode !== 'caller',
    ),
  );
  /** Listeners, names and publishers of the RTMP server, polled while the Inputs tab shows. */
  let rtmp = $state<RtmpOverview | null>(null);
  async function loadRtmp() {
    try {
      rtmp = await api.get<RtmpOverview>('/rtmp');
    } catch {
      rtmp = null;
    }
  }
  $effect(() => {
    if (tab !== 'inputs' || creating || rtmpInputs.length === 0) return;
    void loadRtmp();
    const timer = setInterval(() => void loadRtmp(), 2000);
    return () => clearInterval(timer);
  });

  // DVB inputs show the state of their adapter; the adapter list topic is only open while there is one.
  const hasDvb = $derived(detail?.inputs.some((i) => i.adapter) ?? false);
  $effect(() => {
    if (!hasDvb) return;
    live.watchAdapters();
    return () => live.unwatchAdapters();
  });
  /** The multiplexes that carry a service of this stream. */
  const used = $derived(watched ? usedIn(live.muxConfig, watched) : []);
  const cfg = $derived(watched ? live.streamConfig[watched] : undefined);
  /** The guide channel of the stream (its `epg` section), for the now/next block. */
  const guide = $derived.by(() => {
    const epg = cfg?.epg as { source?: unknown; channel?: unknown } | undefined;
    return typeof epg?.source === 'string' && typeof epg.channel === 'string'
      ? { source: epg.source, channel: epg.channel }
      : null;
  });

  /** Bumped to read the stream again, for a stream that was created a moment before this page opened. */
  let reload = $state(0);
  $effect(() => {
    if (missing && watched && live.rows[watched] && reload < 3) reload += 1;
  });

  $effect(() => {
    const streamId = watched;
    if (streamId === null) return;
    void reload;
    let alive = true;
    loaded = null;
    failure = null;
    missing = false;
    live.watchStream(streamId);
    api
      .get<StreamStatus>(`/streams/${encodeURIComponent(streamId)}/status`)
      .then((status) => {
        if (!alive) return;
        loaded = status;
        live.seedDetail(streamId, status);
      })
      .catch((e: unknown) => {
        if (!alive) return;
        if (e instanceof ApiFailure && e.status === 404) missing = true;
        else failure = errorText(e);
      });
    return () => {
      alive = false;
      live.unwatchStream(streamId);
    };
  });

  // Output bit rates from the byte counters of two consecutive details.
  let previousBytes: { at: number; bytes: Record<string, number> } | null = null;
  $effect(() => {
    if (!watched) return;
    const d = live.details[watched];
    const at = live.detailAt[watched];
    if (!d || !at) return;
    const counters: Record<string, number> = {};
    const rates: Record<string, number> = {};
    for (const o of d.outputs) {
      counters[o.id] = o.bytes;
      const before = previousBytes?.bytes[o.id];
      if (previousBytes && before !== undefined && at > previousBytes.at && o.bytes >= before) {
        rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - previousBytes.at);
      }
    }
    previousBytes = { at, bytes: counters };
    outputRates = rates;
  });

  async function restart() {
    restarting = true;
    try {
      await api.post(`/streams/${encodeURIComponent(watched ?? '')}/restart`);
      toasts.show('ok', 'Stream restarted.');
    } catch (e) {
      toasts.show('bad', `Stream not restarted: ${errorText(e)}`);
    } finally {
      restarting = false;
    }
  }

  let switching = $state<string | null>(null);

  /** Puts `input` on air by hand, or returns to automatic selection (`null`). */
  async function selectInput(input: string | null) {
    switching = input ?? 'auto';
    try {
      await api.post(`/streams/${encodeURIComponent(watched ?? '')}/input`, input === null ? { auto: true } : { input });
      toasts.show('ok', input === null ? 'Automatic input selection is on.' : `Switching to input ${input}.`);
    } catch (e) {
      toasts.show('bad', `Input not switched: ${errorText(e)}`);
    } finally {
      switching = null;
    }
  }

  // The 60 second bit rate chart, from the per-second samples the socket keeps.
  const sparkValues = $derived((watched ? live.spark[watched] : undefined) ?? []);
  const chartTimes = $derived(sparkValues.map((_, i) => live.now - (sparkValues.length - 1 - i) * 1000));
  const rateSeries = $derived<ChartSeries[]>([
    {
      key: 'rate',
      label: 'Bit rate',
      color: row?.status === 'error' ? 'var(--alarm)' : 'var(--accent)',
      values: sparkValues,
      area: true,
      format: (v) => bitrate(v * 1000),
    },
  ]);

  const analyzer = $derived.by((): AnalyzerInfo | null => {
    if (!detail) return null;
    if (source === 'out') return detail.output_analyzer;
    return detail.inputs.find((i) => i.id === source)?.analyzer ?? detail.output_analyzer;
  });
  /** A short name of a detected subtitle track. */
  function subtitleName(s: SubtitleTrackRow): string {
    switch (s.kind) {
      case 'teletext':
        return `Teletext ${s.page ?? ''}`.trim();
      case 'cea608':
        return `CC${s.channel ?? ''}`;
      case 'cea708':
        return 'CEA-708';
      default:
        return 'DVB subtitles';
    }
  }
  const pidTotal = $derived(analyzer ? Math.max(analyzer.bitrate_bps, 1) : 1);
  /** The PSI/SI tree of the side shown; `undefined` until the socket sent it. */
  const tree = $derived(watched ? live.psi[watched]?.[source === 'out' ? OUT_SIDE : source] : undefined);
  /** A side that stopped running falls back to the outgoing stream. */
  $effect(() => {
    if (detail && source !== 'out' && !detail.inputs.some((i) => i.id === source && i.analyzer)) source = 'out';
  });

  // Ten minutes of history, kept in the browser while the page is open.
  const hist = $derived(watched ? live.detailHistory[watched] : undefined);
  const histDomain = $derived<[number, number]>([live.now - DETAIL_KEEP * 1000, live.now]);
  const rateHistory = $derived<ChartSeries[]>([
    {
      key: 'out',
      label: 'Outgoing',
      color: 'var(--accent)',
      values: hist?.outBps ?? [],
      area: true,
      format: (v) => bitrate(v),
    },
    {
      key: 'in',
      label: 'Input on air',
      color: 'var(--series2)',
      values: hist?.inBps ?? [],
      dash: '4 3',
      format: (v) => bitrate(v),
    },
  ]);
  const errorHistory = $derived<ChartSeries[]>([
    { key: 'cc', label: 'CC errors', color: 'var(--alarm)', values: hist?.cc ?? [], format: (v) => `${int(v)}/s` },
    { key: 'pes', label: 'PES errors', color: 'var(--caution)', values: hist?.pes ?? [], dash: '4 3', format: (v) => `${int(v)}/s` },
    { key: 'pcr', label: 'PCR jumps', color: 'var(--series2)', values: hist?.pcr ?? [], dash: '1 3', format: (v) => `${int(v)}/s` },
  ]);

  const events = $derived((watched ? live.events[watched] : undefined) ?? []);
  const eventText: Record<string, string> = {
    input_switch: 'Input switch',
    input_down: 'Input down',
    input_up: 'Input back',
    all_failed: 'All inputs failed',
    stopped: 'Stopped',
    manual: 'Manual selection',
    bad_key: 'Wrong key',
    cam_switch: 'Softcam switch',
    cam_down: 'Softcam down',
    cw_timeout: 'ECM timeout',
    ecmg_down: 'ECMG down',
    cp_extended: 'Crypto period extended',
    scte35: 'SCTE-35 cue',
    rtmp_publish_start: 'Publisher connected',
    rtmp_publish_end: 'Publisher left',
  };

  /** Microseconds as milliseconds with one decimal. */
  function ms(us: number): string {
    return `${(us / 1000).toFixed(1)} ms`;
  }

  const priority = $derived.by(() => {
    if (!detail || !row?.active_input) return null;
    const activeId = row.active_input.id;
    const input = detail.inputs.find((i) => i.id === activeId);
    return input ? { index: input.priority - 1, total: detail.inputs.length } : null;
  });

  async function remove() {
    if (!row || !watched) return;
    removing = true;
    const done = await deleteStream(watched, row.name);
    removing = false;
    if (done) window.location.hash = '#/streams';
  }

  // ---- what the tabs show -----------------------------------------------------------------

  const tabItems = $derived(
    streamTabs
      .filter((t) => !creating || t.settings)
      .map((t) => ({
        key: t.key,
        label: t.label,
        count: t.key === 'sessions' ? (row?.sessions ?? 0) : undefined,
        dirty: s.dirtyTabs.has(t.key),
        problems: s.problemsIn(t.key),
      })),
  );

  /** Settings the Overview draws in their own places; the rest of the schema follows below them. */
  const CLAIMED = ['id', 'name', 'description', 'tags', 'category', 'enabled', 'on_demand', 'inputs', 'backup', 'processing', 'outputs', 'epg', 'scramble', 'play', 'image'];
  const moreKeys = $derived(Object.keys(s.props).filter((k) => !CLAIMED.includes(k)));
  /** Some of those settings have a value, or a problem: the group opens by itself. */
  const moreSet = $derived(moreKeys.some((k) => s.draft?.[k] !== undefined && s.draft?.[k] !== null && s.draft?.[k] !== ''));
  const moreProblems = $derived(moreKeys.some((k) => (s.ctx?.under(k) ?? 0) > 0));

  const title = $derived(creating ? (from ? `Duplicate ${from}` : 'New stream') : '');
  const liveInput = (item: Record<string, unknown>): InputInfo | undefined => detail?.inputs.find((i) => i.id === item?.id);
  const liveOutput = (item: Record<string, unknown>): OutputInfo | undefined => detail?.outputs.find((o) => o.id === item?.id);
</script>

{#snippet crumb()}
  <a href="#/streams" class="back"><Icon name="back" size={14} /> All streams</a>
{/snippet}

{#snippet lead()}
  {#if creating}
    <h1 class="title display">{title}</h1>
    <p class="context">{from ? 'A copy of this stream; nothing is saved until you create it.' : 'Add a stream to the config file.'}</p>
  {:else if row}
    <h1 class="title display">{row.name}</h1>
    <div class="idline">
      <span class="mono">{row.id}</span>
      {#each row.tags as t (t)}<span class="tag">{t}</span>{/each}
      {#if row.description}<span class="t-small">{row.description}</span>{/if}
    </div>
    {#if used.length > 0}
      <div class="usedin t-small">
        Used in {used.length === 1 ? 'multiplex' : 'multiplexes'}
        {#each used as u, i (`${u.id}-${u.serviceId}`)}
          <a href={muxHref(u.id)}>{u.name}</a> <span class="num">(service {u.serviceId})</span>{i < used.length - 1 ? ', ' : ''}
        {/each}
      </div>
    {/if}
    {#if guide}<NowNext source={guide.source} channel={guide.channel} />{/if}
    {#if auth.canOperate}
      <div class="edits" role="group" aria-label="Manage this stream">
        <span class="onoff">
          <Switch
            checked={row.enabled}
            label="Turn this stream {row.enabled ? 'off' : 'on'}"
            disabledReason={switchReason()}
            onchange={(next) => void setStreamEnabled(watched ?? '', row.name, next)}
          />
          <span class="t-label">{row.enabled ? 'On' : 'Off'}</span>
        </span>
        {#if !auth.canAdmin}
          <!-- Operators can only turn streams on and off. -->
        {:else if live.canEditConfig}
          <a class="btn" href={newStreamHref(watched ?? undefined)}><Icon name="copy" size={15} /> Duplicate</a>
          <ConfirmButton
            label="Delete"
            confirmText="Delete this stream from the config?"
            danger
            busy={removing}
            onconfirm={remove}
          >
            {#snippet icon()}<Icon name="trash" size={15} />{/snippet}
          </ConfirmButton>
        {/if}
      </div>
    {/if}
  {:else}
    <h1 class="title display">{id}</h1>
  {/if}
{/snippet}

{#snippet tabsRow()}
  <Tabs
    items={tabItems}
    current={tab}
    href={(k) => (creating ? newStreamHref(from ?? undefined, k) : streamHref(watched ?? '', k))}
    label="Stream sections"
  />
{/snippet}

<PageHeader {crumb} lead={missing || s.missing ? undefined : lead} title={missing || s.missing ? (id ?? 'Stream') : undefined} tabs={missing || s.missing ? undefined : tabsRow} />

<div class="pg" class:stale={live.stale}>
  {#if missing || s.missing}
    <div class="panel gone">
      <strong>The stream <span class="mono">{id}</span> does not exist.</strong>
      <span class="muted">It may have been removed from the config. Go back to the stream list to pick another one.</span>
    </div>
  {:else if !creating && !row && !detail}
    <div class="panel gone muted">{failure ?? 'Loading stream.'}</div>
  {:else if creating && !s.editable}
    <EditNotices {s} />
    <div class="panel gone muted">Streams are added by an administrator.</div>
  {:else if creating || row}
    {#if failure}
      <div class="panel warnbox">Could not load the details: {failure}. Check that gammity is still running.</div>
    {/if}
    {#if settingsTab}<EditNotices {s} />{/if}
    <StreamSuggestions {s} {tab} pids={detail?.output_analyzer.pids.map((p) => String(p.pid)) ?? []} />

    {#snippet settingsOnly(body: import('svelte').Snippet)}
      {#if s.failure}
        <div class="panel alert">Could not open the settings: {s.failure}</div>
      {:else if !s.ctx || !s.loaded}
        <div class="panel gone muted" aria-busy="true">Loading the settings.</div>
      {:else}
        {#key s.ctx}
          <FormScope ctx={s.ctx}>{@render body()}</FormScope>
        {/key}
      {/if}
    {/snippet}

    {#if tab === 'overview'}
      {#if row}
        <div class="hero">
        <div class="preview">
          <PreviewFrame {row} large />
          <PictureControl {row} />
        </div>

        <div class="panel health">
          <div class="h-top">
            <div class="h-status">
              <span class="st"><StatusMark status={row.status} size={13} /></span>
              {#if row.status === 'onair' && row.online_since_ms}
                <span class="t-small num">for {duration((live.now - row.online_since_ms) / 1000)}</span>
              {/if}
            </div>
            {#if auth.canOperate}
              <ConfirmButton
                label="Restart stream"
                confirmText="Restart this stream?"
                busy={restarting}
                disabled={!row.enabled}
                title={row.enabled ? 'Restart the stream task and its inputs' : 'The stream is off'}
                onconfirm={restart}
              >
                {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
              </ConfirmButton>
            {/if}
          </div>
          {#if row.issue}<p class="issue">{capital(row.issue)}. Check the source or switch to a backup input.</p>{/if}

          <div class="h-chart">
            <div class="t-label">Bit rate, last 60 seconds</div>
            <div class="big num">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}</div>
            <Chart
              times={chartTimes}
              series={rateSeries}
              domain={[live.now - 60_000, live.now]}
              height={112}
              left={{ kind: 'rate', perUnit: 1000 }}
              empty="Collecting bit rate samples."
              label="Bit rate of the last 60 seconds"
            />
          </div>

          <dl class="facts">
            <div>
              <dt>CC errors</dt>
              <dd class="num" class:bad={row.cc_errors_1m > 0}>{int(row.cc_errors_1m)} <span class="t-small">in the last minute, {int(row.cc_errors)} in total</span></dd>
            </div>
            <div>
              <dt>Active input</dt>
              <dd>
                {#if row.active_input}
                  {row.active_input.id} <span class="t-small">{row.active_input.kind}{priority ? `, priority ${priority.index + 1} of ${priority.total}` : ''}</span>
                {:else}
                  <span class="bad">None</span>
                {/if}
              </dd>
            </div>
            <div>
              <dt>Viewers</dt>
              <dd class="num">{int(row.sessions)} <span class="t-small">{row.outputs_running} of {row.outputs_total} outputs running</span></dd>
            </div>
            <div>
              <dt>Restarts</dt>
              <dd class="num" class:warn={row.restarts > 0}>{int(row.restarts)} <span class="t-small">{row.scrambled ? 'scrambled' : 'not scrambled'}</span></dd>
            </div>
          </dl>
        </div>
      </div>


        {#if auth.canOperate && watched && cfg?.processing?.scte35?.insert}
          <AdBreakControl streamId={watched} {events} />
        {/if}

        {#if detail}
        {#if detail.warnings.length > 0}
          <div class="panel warnbox">
            <strong>Check the config:</strong>
            <ul>
              {#each detail.warnings as w (w)}<li>{w}</li>{/each}
            </ul>
          </div>
        {/if}
        {#if id}<QualityPanel {id} quality={detail.quality} />{/if}
        <div class="panel chainbox">
          <div class="panel-head">Signal chain</div>
          <div class="chainpad">
            <SignalChain {row} {detail} {cfg} {outputRates} spark={sparkValues} />
          </div>
        </div>
      {:else if !failure}
        <div class="panel gone muted">Loading the signal chain.</div>
      {/if}
      {/if}

      {#snippet general()}
        <SettingsPanel
          title="General"
          intro={creating ? 'A stream needs an id and at least one input; the rest can wait.' : undefined}
        >
          <div class="fgrid">
            <Field node={s.props.id} bind:value={s.draft.id} path="id" required />
            <Field node={s.props.name} bind:value={s.draft.name} path="name" />
            <Field node={s.props.description} bind:value={s.draft.description} path="description" />
            <Field node={s.props.tags} bind:value={s.draft.tags} path="tags" />
            <Field node={s.props.category} bind:value={s.draft.category} path="category" />
          </div>
          {#if s.renamed}
            <p class="note">
              Saving renames this stream to <strong class="mono">{s.mine.id}</strong>. Viewers on the old address are disconnected and its
              play URLs stop working; multiplexes, other streams and EPG mappings that name it are updated.
            </p>
          {/if}
          {#if creating}
            <Field node={s.props.enabled} bind:value={s.draft.enabled} path="enabled" label="Enabled (the stream runs)" />
          {/if}
          <Field node={s.props.on_demand} bind:value={s.draft.on_demand} path="on_demand" label="Start only while someone is watching" />
        </SettingsPanel>
        {#if moreKeys.length > 0 && (moreSet || !!s.editable)}
          <details class="panel more" open={moreSet || moreProblems}>
            <summary>More settings</summary>
            <div class="fgrid">
              {#each moreKeys as key (key)}
                <Field node={s.props[key]} bind:value={s.draft[key]} path={key} />
              {/each}
            </div>
          </details>
        {/if}
      {/snippet}
      {@render settingsOnly(general)}
    {:else if tab === 'inputs'}
      {#snippet inputEntry(item: Record<string, unknown>)}
        {#if detail}
          <InputStatus input={liveInput(item)} automatic={detail.backup.automatic} busy={switching !== null} onselect={(i) => selectInput(i)} />
        {/if}
      {/snippet}
      {#snippet inputsBody()}
        {#if detail}
          <section class="panel failover" aria-label="Input selection">
            <Switch
              checked={detail.backup.automatic}
              label="Automatic input selection"
              disabledReason={detail.backup.automatic ? 'Automatic selection is on; switch to an input to select it by hand' : undefined}
              onchange={(next) => {
                if (next) selectInput(null);
              }}
            />
            <span>Automatic</span>
            <span class="t-small">
              {#if detail.backup.automatic}
                Mode {detail.backup.mode ?? 'active'}: the stream fails over by priority{detail.backup.mode === 'active' || !detail.backup.mode ? ' and returns to a higher priority input' : ''}.
              {:else}
                Input {detail.backup.manual} was selected by hand; it stays on air until you turn automatic selection back on.
              {/if}
              {#if detail.backup.all_failed}<span class="bad">All inputs failed.</span>{/if}
              {#if detail.backup.last_switch}
                {@const m = detail.backup.last_switch.measured}
                Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason} ({dateTime(detail.backup.last_switch.at_ms)}{#if m?.gap_ms != null}; gap {m.gap_ms} ms{m.keyframe_aligned ? ', at a keyframe' : ', not at a keyframe'}{/if}).
              {/if}
            </span>
          </section>
        {/if}
        <SettingsPanel title="Inputs" intro="Inputs are tried by priority. The first one that is healthy goes on air; the others wait as backups.">
          <Field node={s.props.inputs} bind:value={s.draft.inputs} path="inputs" label="Inputs" required headless entry={creating ? undefined : inputEntry} />
        </SettingsPanel>
        <SettingsPanel title="Failover" intro="Leave a setting empty to use the global failover settings. Only what you set here overrides them.">
          <Field node={s.props.backup} bind:value={s.draft.backup} path="backup" bare />
        </SettingsPanel>
        {#if !creating}
          {#each rtmpInputs as item (String(item.id))}
            <RtmpPanel stream={watched ?? ''} input={item} overview={rtmp} onchange={loadRtmp} />
          {/each}
        {/if}
        {#if detail}
          {#each detail.inputs.filter((i) => i.descramble) as input (input.id)}
            {#if input.descramble}<DescramblePanel input={input.id} d={input.descramble} active={input.active} />{/if}
          {/each}
          <section class="panel events" aria-label="Events">
            <div class="panel-head">Events</div>
            {#if events.length > 0}
              <ol class="evlist">
                {#each events as e (`${e.at_ms}-${e.kind}-${e.input ?? ''}-${e.scte35?.seq ?? ''}`)}
                  <li>
                    <span class="num t-small">{dateTime(e.at_ms)}</span>
                    <span class="evkind" class:bad={e.kind === 'all_failed' || e.kind === 'input_down' || e.kind === 'bad_key' || e.kind === 'cam_down' || e.kind === 'ecmg_down'} class:ok={e.kind === 'input_up'}>{eventText[e.kind] ?? e.kind}</span>
                    <span>
                      {#if e.kind === 'input_switch' || e.kind === 'manual'}
                        {e.from ? `${e.from} to ${e.input ?? '-'}` : (e.input ?? '')}:
                      {:else if e.input}
                        {e.input}:
                      {/if}
                      {e.reason}
                    </span>
                  </li>
                {/each}
              </ol>
            {:else if detail.backup.last_switch}
              <p class="t-small evnone">
                No events since this page opened. Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason} ({dateTime(detail.backup.last_switch.at_ms)}).
              </p>
            {:else}
              <p class="t-small evnone">No events since this page opened. Input switches show up here as they happen.</p>
            {/if}
          </section>
        {/if}
      {/snippet}
      {@render settingsOnly(inputsBody)}
    {:else if tab === 'processing'}
      {#snippet processingBody()}
        <SettingsPanel title="Processing" intro="What happens to the transport stream between the input and the outputs.">
          <Field node={s.props.processing} bind:value={s.draft.processing} path="processing" bare />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(processingBody)}
    {:else if tab === 'outputs'}
      {#snippet outputEntry(item: Record<string, unknown>)}
        {#if detail}
          <OutputStatus output={liveOutput(item)} rate={outputRates[String(item?.id)]} sessionsHref={streamHref(watched ?? '', 'sessions')} />
        {/if}
      {/snippet}
      {#snippet outputsBody()}
        <SettingsPanel title="Outputs">
          <Field node={s.props.outputs} bind:value={s.draft.outputs} path="outputs" label="Outputs" headless entry={creating ? undefined : outputEntry} />
        </SettingsPanel>
        {#if detail}
          <p class="t-small num">
            {int(detail.counters.input_packets)} packets in, {int(detail.counters.output_packets)} out,
            {int(detail.counters.input_lagged_chunks)} chunks missed, {int(detail.counters.starts)} starts, {int(detail.counters.panics)} panics.
          </p>
        {/if}
      {/snippet}
      {@render settingsOnly(outputsBody)}
    {:else if tab === 'epg'}
      {#snippet epgBody()}
        <SettingsPanel title="Guide" intro="Pick the EPG source and channel to send as EIT, and the XMLTV id to export it under.">
          <Field node={s.props.epg} bind:value={s.draft.epg} path="epg" label="Use EPG for this stream" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(epgBody)}
    {:else if tab === 'access'}
      {#snippet accessBody()}
        {#if detail?.scramble}<ScramblePanel s={detail.scramble} title="Simulcrypt scrambling" />{/if}
        <SettingsPanel
          title="Scrambling"
          intro="Scramble this stream with one or more CA systems from cas[]. Every output of the stream is scrambled, so HLS, DASH and preview outputs are not possible while this is set."
        >
          <Field node={s.props.scramble} bind:value={s.draft.scramble} path="scramble" label="Simulcrypt scrambling" />
        </SettingsPanel>
        <SettingsPanel title="Access" intro="Who may watch this stream. Without an override the global access policy applies.">
          <Field node={s.props.play} bind:value={s.draft.play} path="play" label="Override the access policy for this stream" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(accessBody)}
    {:else if tab === 'logs'}
      <LogView stream={watched ?? ''} height="calc(100vh - 330px)" />
    {:else if tab === 'advanced'}
      {#snippet advancedBody()}
        <AdvancedJson {s} />
        <p class="t-small">Changes here join the unsaved changes of the other tabs. To change the whole config, use Settings, Raw JSON.</p>
      {/snippet}
      {@render settingsOnly(advancedBody)}
    {:else if !detail}
      <div class="panel gone muted">{failure ? 'Details are not available.' : 'Loading details.'}</div>
    {:else if tab === 'analysis'}
      <div class="panel">
        <div class="panel-head">
          <span>Analysis of</span>
          <div class="seg" role="group" aria-label="Analyzer source">
            <button type="button" aria-pressed={source === 'out'} onclick={() => (source = 'out')}>Outgoing stream</button>
            {#each detail.inputs.filter((i) => i.analyzer) as input (input.id)}
              <button type="button" aria-pressed={source === input.id} onclick={() => (source = input.id)}>Input {input.id}</button>
            {/each}
          </div>
        </div>
        {#if analyzer}
          <div class="nums num">
            <span>Bit rate <strong>{bitrate(analyzer.bitrate_bps)}</strong></span>
            <span>Packets <strong>{int(analyzer.packets)}</strong></span>
            <span>CC errors <strong class:bad={analyzer.cc_errors > 0}>{int(analyzer.cc_errors)}</strong></span>
            <span title="PES start code and length errors">PES errors <strong class:bad={analyzer.pes_start_errors + analyzer.pes_length_errors > 0}>{int(analyzer.pes_start_errors + analyzer.pes_length_errors)}</strong></span>
            <span title="PCR jumps without discontinuity indicator">PCR jumps <strong class:bad={analyzer.pcr_discontinuities > 0}>{int(analyzer.pcr_discontinuities)}</strong></span>
            <span title="Largest PCR jitter of any PID in the last second, an estimate against arrival time">PCR jitter <strong>{ms(analyzer.pcr_jitter_us)}</strong></span>
            <span>Sync errors <strong class:bad={analyzer.sync_errors > 0}>{int(analyzer.sync_errors)}</strong></span>
            <span>TEI <strong class:bad={analyzer.tei_errors > 0}>{int(analyzer.tei_errors)}</strong></span>
            <span>
              {#if analyzer.onair}<strong class="ok">Online</strong>{:else}<strong class="bad">No signal</strong>{/if}
              {#if analyzer.scrambled}<strong class="warn">Scrambled</strong>{/if}
            </span>
          </div>
          {#if (analyzer.subtitles ?? []).length > 0}
            <div class="subs" aria-label="Subtitle tracks">
              <span class="t-label">Subtitles</span>
              {#each analyzer.subtitles ?? [] as s (`${s.kind}-${s.pid}-${s.page ?? ''}-${s.channel ?? ''}`)}
                <span
                  class="subtrack"
                  title={s.convertible
                    ? 'HLS and DASH outputs can offer this track as text'
                    : 'Passed through in TS outputs; not converted to text'}
                >
                  <strong>{subtitleName(s)}</strong>
                  {#if s.language}<span class="num">{s.language}</span>{/if}
                  {#if s.hearing_impaired}<span>hard of hearing</span>{/if}
                  <span class="num muted">PID {s.pid}</span>
                  <span class:muted={!s.convertible}>{s.convertible ? (s.kind === 'dvb_subtitle' ? 'text (OCR)' : 'text') : 'passthrough'}</span>
                  {#if s.kind === 'dvb_subtitle' && s.ocr}
                    {@const ocr = s.ocr}
                    <span
                      class="ocr"
                      class:ok={ocr.status === 'active'}
                      class:muted={ocr.status === 'off'}
                      class:warn={ocr.status.startsWith('unavailable')}
                      title={`OCR ${ocr.status}`}
                    >
                      {ocr.status === 'active' ? 'OCR active' : ocr.status === 'off' ? 'OCR off' : 'OCR unavailable'}
                    </span>
                    {#if ocr.status === 'active'}
                      {#if ocr.last_text}<span class="ocrtext" title={ocr.last_text}>{ocr.last_text}</span>{/if}
                      <span class="num muted" title="Average and last recognition time">
                        avg {ocr.average_us != null ? (ocr.average_us / 1000).toFixed(1) : '-'} ms, last {ocr.last_us != null
                          ? (ocr.last_us / 1000).toFixed(1)
                          : '-'} ms
                      </span>
                      <span class="num muted" title="Recognised, reused (cache or repeat), skipped (workers busy)">
                        {int(ocr.events)} recognised, {int(ocr.reused)} reused, {int(ocr.skipped)} skipped
                      </span>
                    {/if}
                  {/if}
                </span>
              {/each}
            </div>
          {/if}
          <div class="split">
            <div class="scroll tracks">
              <PidTable pids={analyzer.pids} total={pidTotal} />
            </div>
            <div class="psibox">
              <div class="t-label">PSI/SI tree</div>
              {#if tree}
                <PsiTreeView {tree} time_ms={analyzer.stream_time_ms} />
              {:else if tree === null}
                <p class="muted">The tree was cleared: this side stopped.</p>
              {:else}
                <p class="muted">No tables received yet.</p>
              {/if}
            </div>
          </div>
        {/if}
      </div>
      {#if source === 'out' && watched}
        <Scte35Cues streamId={watched} {events} />
      {/if}
      <div class="charts">
        <div class="panel chart">
          <div class="panel-head">Bit rate, last 10 minutes</div>
          <div class="chartpad">
            <Chart
              times={hist?.times ?? []}
              series={rateHistory}
              domain={histDomain}
              height={170}
              left={{ kind: 'rate' }}
              empty="Collecting samples while this page is open."
              label="Bit rate of the outgoing stream and the input on air, last 10 minutes"
            />
          </div>
        </div>
        <div class="panel chart">
          <div class="panel-head">Errors per second, last 10 minutes</div>
          <div class="chartpad">
            <Chart
              times={hist?.times ?? []}
              series={errorHistory}
              domain={histDomain}
              height={170}
              left={{ kind: 'count', minTop: 2 }}
              empty="Collecting samples while this page is open."
              label="CC errors, PES errors and PCR jumps of the outgoing stream per second, last 10 minutes"
            />
          </div>
        </div>
      </div>
    {:else if tab === 'sessions'}
      <SessionsTable streamId={watched ?? ''} />
    {/if}

    {#if settingsTab}<EditBar {s} createLabel="Create" />{/if}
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
    text-decoration: underline;
  }
  .title {
    font-size: 36px;
    font-weight: 700;
    line-height: 1.1;
    letter-spacing: 0.005em;
  }
  .context {
    margin: 4px 0 0;
    color: var(--muted);
  }
  .edits {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    margin-top: 12px;
  }
  .onoff {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    margin-right: 6px;
  }
  .usedin {
    margin-top: 3px;
  }
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px 8px;
    margin-top: 4px;
    color: var(--muted);
  }
  .gone {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 36px 20px;
    text-align: center;
    align-items: center;
  }
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .ok {
    color: var(--onair);
    font-weight: 600;
  }
  .warn {
    color: var(--caution);
    font-weight: 600;
  }
  .warnbox {
    padding: 11px 16px;
    border-color: color-mix(in srgb, var(--caution) 45%, var(--line));
    background: color-mix(in srgb, var(--caution) 8%, var(--surface));
  }
  .warnbox ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  .note {
    margin: 0;
    padding: 9px 12px;
    border: 1px solid color-mix(in srgb, var(--caution) 50%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 8%, var(--surface));
    font-size: 13.5px;
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
  .hero {
    display: grid;
    grid-template-columns: minmax(300px, 480px) minmax(0, 1fr);
    gap: 16px;
    align-items: start;
  }
  .health {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px 18px 16px;
  }
  .h-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  .h-status {
    display: flex;
    align-items: baseline;
    gap: 10px;
  }
  .st {
    font-size: 20px;
    font-weight: 600;
  }
  .issue {
    margin: 0;
    color: var(--alarm);
    font-weight: 500;
  }
  .h-chart .big {
    font-size: 30px;
    font-weight: 600;
    line-height: 1.2;
    margin-bottom: 4px;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px 24px;
    margin: 0;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }
  .facts dt {
    color: var(--muted);
    font-size: 13px;
    font-weight: 500;
  }
  .facts dd {
    margin: 1px 0 0;
    font-size: 17px;
    font-weight: 600;
  }
  .facts dd .t-small {
    font-weight: 400;
  }
  .chainpad {
    padding: 16px 18px 18px;
  }
  .scroll {
    overflow-x: auto;
  }
  .failover {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    padding: 10px 16px;
  }
  .failover .t-small {
    flex: 1 1 260px;
  }
  .nums {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 26px;
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
    color: var(--muted);
    font-size: 13.5px;
  }
  .nums strong {
    color: var(--ink);
    margin-left: 4px;
  }
  .nums strong.bad {
    color: var(--alarm);
  }
  .nums strong.ok {
    color: var(--onair);
  }
  .nums strong.warn {
    color: var(--caution);
  }
  .subs {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 16px;
    align-items: baseline;
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
  }
  .subtrack {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
    min-width: 0;
    max-width: 100%;
  }
  .ocr.ok {
    color: var(--onair);
  }
  .ocr.warn {
    color: var(--caution);
  }
  .ocrtext {
    max-width: 32ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-style: italic;
  }
  .split {
    display: grid;
    grid-template-columns: minmax(0, 7fr) minmax(0, 4fr);
  }
  .tracks {
    border-right: 1px solid var(--line);
  }
  .psibox {
    padding: 12px 16px;
    overflow-x: auto;
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 16px;
    margin-top: 16px;
  }
  .chartpad {
    padding: 10px 14px 12px;
  }
  .evlist {
    margin: 0;
    padding: 4px 0;
    list-style: none;
    max-height: 320px;
    overflow-y: auto;
  }
  .evlist li {
    display: grid;
    grid-template-columns: 11rem 9.5rem minmax(0, 1fr);
    gap: 10px;
    align-items: baseline;
    padding: 5px 16px;
    border-bottom: 1px solid var(--line);
  }
  .evlist li:last-child {
    border-bottom: 0;
  }
  .evkind {
    font-weight: 600;
  }
  .evnone {
    margin: 0;
    padding: 12px 16px;
  }
  @media (max-width: 1100px) {
    .hero {
      grid-template-columns: minmax(0, 1fr);
    }
    .preview {
      max-width: 480px;
    }
    .split,
    .charts {
      grid-template-columns: minmax(0, 1fr);
    }
    .evlist li {
      grid-template-columns: minmax(0, 1fr);
      gap: 0;
    }
    .tracks {
      border-right: 0;
      border-bottom: 1px solid var(--line);
    }
  }
  .more > summary {
    cursor: pointer;
    padding: 10px 16px;
    font-size: 14px;
    font-weight: 600;
  }
  .more[open] > summary {
    border-bottom: 1px solid var(--line);
  }
  .more > .fgrid {
    padding: 16px 18px 18px;
  }
</style>
