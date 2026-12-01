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
  import { playUrls } from '../lib/playurls';
  import { usedIn } from '../lib/muxcfg';
  import { deleteStream, setStreamEnabled, switchReason } from '../lib/streamactions';
  import { toasts } from '../lib/toast.svelte';
  import AdvancedJson from '../lib/components/AdvancedJson.svelte';
  import CaBadge from '../lib/components/CaBadge.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../lib/components/DescramblePanel.svelte';
  import T2miPanel from '../lib/components/T2miPanel.svelte';
  import StableLine from '../lib/components/StableLine.svelte';
  import EditBar from '../lib/components/EditBar.svelte';
  import EditNotices from '../lib/components/EditNotices.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import InputStatus from '../lib/components/InputStatus.svelte';
  import LogView from '../lib/components/LogView.svelte';
  import NowNext from '../lib/components/NowNext.svelte';
  import OutputStatus from '../lib/components/OutputStatus.svelte';
  import PlayEmbed from '../lib/components/PlayEmbed.svelte';
  import PlayUrls from '../lib/components/PlayUrls.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PidTable from '../lib/components/PidTable.svelte';
  import AdBreakControl from '../lib/components/AdBreakControl.svelte';
  import Scte35Cues from '../lib/components/Scte35Cues.svelte';
  import PsiTreeView from '../lib/components/PsiTreeView.svelte';
  import PictureControl from '../lib/components/PictureControl.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import ScramblePanel from '../lib/components/ScramblePanel.svelte';
  import QualityBadge from '../lib/components/QualityBadge.svelte';
  import QualityPanel from '../lib/components/QualityPanel.svelte';
  import DvrPanel from '../lib/components/DvrPanel.svelte';
  import ForwardPanel from '../lib/components/ForwardPanel.svelte';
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
    dvr_disk_full: 'Archive disk full',
    dvr_recording: 'Archive recording',
    transcoder_down: 'Transcoder down',
    transcoder_up: 'Transcoder running',
    transcoder_slow: 'Transcoder slow',
    gpu_degraded: 'GPU degraded',
    link_peer_refused: 'Link peer refused',
    cluster_controller_changed: 'Cluster controller changed',
    input_stalled: 'Input stalled',
    mirror_down: 'Mirror down',
    buffer_underrun: 'Buffer ran dry',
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
  const CLAIMED = ['id', 'name', 'description', 'tags', 'category', 'enabled', 'on_demand', 'inputs', 'backup', 'processing', 'outputs', 'epg', 'scramble', 'play', 'image', 'dvr', 'cluster'];
  const moreKeys = $derived(Object.keys(s.props).filter((k) => !CLAIMED.includes(k)));
  /** Some of those settings have a value, or a problem: the group opens by itself. */
  const moreSet = $derived(moreKeys.some((k) => s.draft?.[k] !== undefined && s.draft?.[k] !== null && s.draft?.[k] !== ''));
  const moreProblems = $derived(moreKeys.some((k) => (s.ctx?.under(k) ?? 0) > 0));

  const title = $derived(creating ? (from ? `Duplicate ${from}` : 'New stream') : '');

  /** Every address the stream's outputs expose, from the config and the listeners. */
  const urls = $derived(
    cfg && watched ? playUrls(cfg, live.configRaw, { protocol: window.location.protocol, hostname: window.location.hostname, port: window.location.port }) : [],
  );

  /** The tracks of an analyzer as short lines: `v1 H.264 (4.80 Mbit/s)`. */
  function mediaLines(a: AnalyzerInfo | null | undefined): string[] {
    if (!a) return [];
    const count: Record<string, number> = {};
    const out: string[] = [];
    for (const p of a.pids) {
      const prefix = { video: 'v', audio: 'a', subtitle: 's', teletext: 't' }[p.kind as string];
      if (!prefix) continue;
      count[prefix] = (count[prefix] ?? 0) + 1;
      out.push(`${prefix}${count[prefix]} ${p.codec ?? p.label}${p.language ? ` ${p.language}` : ''} (${bitrate(p.bitrate_bps)})`);
    }
    return out;
  }
  const inputMedia = $derived(mediaLines(detail?.inputs.find((i) => i.active)?.analyzer));
  const outputMedia = $derived(mediaLines(detail?.output_analyzer));

  /** Static or on demand: the `on_demand` setting of the draft (the Save button writes it). */
  const onDemand = $derived(Boolean(s.draft?.on_demand));
  function setOnDemand(on: boolean) {
    if (!s.loaded || !s.editable || on === onDemand) return;
    s.draft.on_demand = on ? {} : null;
  }
  const liveInput = (item: Record<string, unknown>): InputInfo | undefined => detail?.inputs.find((i) => i.id === item?.id);
  const liveOutput = (item: Record<string, unknown>): OutputInfo | undefined => detail?.outputs.find((o) => o.id === item?.id);
</script>

{#snippet lead()}
  {#if creating}
    <p class="context">{from ? 'A copy of this stream; nothing is saved until you create it.' : 'Add a stream to the config file.'}</p>
  {:else if row}
    <div class="idline">
      <span class="mono">{row.id}</span>
      {#each row.tags as t (t)}<span class="tag">{t}</span>{/each}
      {#if row.description}<span class="t-small">{row.description}</span>{/if}
      {#if auth.canAdmin && live.canEditConfig}
        <a class="dup" href={newStreamHref(watched ?? undefined)}><Icon name="copy" size={14} /> Duplicate</a>
      {/if}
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

{#snippet removeBtn()}
  {#if auth.canAdmin && live.canEditConfig}
    <ConfirmButton
      label="Delete stream"
      confirmText="Delete this stream from the config?"
      danger
      busy={removing}
      onconfirm={remove}
    >
      {#snippet icon()}<Icon name="trash" size={15} />{/snippet}
    </ConfirmButton>
  {/if}
{/snippet}

<PageHeader
  plain
  crumbs={[
    { label: 'Streams', href: '#/streams' },
    { label: creating ? title : (row?.name ?? id ?? 'Stream'), href: !creating && !missing && !s.missing ? streamHref(watched ?? '') : undefined },
    ...(!missing && !s.missing ? [{ label: streamTabs.find((t) => t.key === tab)?.label ?? 'Overview' }] : []),
  ]}
  lead={missing || s.missing ? undefined : lead}
  tabs={missing || s.missing ? undefined : tabsRow}
/>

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
    {#if row?.origin}
      <div class="panel muted derivednote" role="note">
        Derived by {row.origin.reason} of the gammity link{row.origin.providers?.length ? ` from ${row.origin.providers.join(', ')}` : ''}. It is not in the config file and is read-only here: change the rule, or add a stream with the same id to override it.
      </div>
    {:else if row?.derived?.length}
      <div class="panel muted derivednote" role="note">
        Taken over from the gammity link (read-only, not in the config file):
        {row.derived.map((p) => `${p.kind} ${p.id} (${p.origin.reason})`).join('; ')}.
      </div>
    {/if}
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
      {#snippet general()}
        <SettingsPanel
          title="Stream"
          intro={creating ? 'A stream needs an id and at least one input; the rest can wait.' : undefined}
        >
          <div class="fgrid top">
            <Field node={s.props.id} bind:value={s.draft.id} path="id" required />
            <Field node={s.props.name} bind:value={s.draft.name} path="name" />
            <Field node={s.props.description} bind:value={s.draft.description} path="description" />
            <Field node={s.props.category} bind:value={s.draft.category} path="category" />
            <Field node={s.props.tags} bind:value={s.draft.tags} path="tags" />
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
        </SettingsPanel>
      {/snippet}
      {#snippet moreSettings()}
        <SettingsPanel title="Operation">
          <Field node={s.props.on_demand} bind:value={s.draft.on_demand} path="on_demand" label="Start only while someone is watching" />
        </SettingsPanel>
        {#if moreKeys.length > 0 && (moreSet || !!s.editable)}
          <details class="panel more" open={moreProblems}>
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

      {#if row}
        <div class="hero">
          <section class="panel ctl" aria-label="Control and preview">
            <div class="ctl-bar">
              {#if auth.canOperate}
                <button
                  type="button"
                  class="btn"
                  disabled={switchReason() !== undefined}
                  title={switchReason()}
                  onclick={() => void setStreamEnabled(watched ?? '', row.name, !row.enabled)}
                >
                  {row.enabled ? 'Disable' : 'Enable'}
                </button>
                <ConfirmButton
                  label="Restart"
                  confirmText="Restart this stream?"
                  busy={restarting}
                  disabled={!row.enabled}
                  title={row.enabled ? 'Restart the stream task and its inputs' : 'The stream is off'}
                  onconfirm={restart}
                >
                  {#snippet icon()}<Icon name="restart" size={15} />{/snippet}
                </ConfirmButton>
              {/if}
              <div class="seg mode" role="group" aria-label="Mode">
                <button type="button" aria-pressed={!onDemand} disabled={!s.editable} onclick={() => setOnDemand(false)}>Static</button>
                <button type="button" aria-pressed={onDemand} disabled={!s.editable} onclick={() => setOnDemand(true)}>On demand</button>
              </div>
            </div>
            <div class="preview">
              <PreviewFrame {row} large />
              <PictureControl {row} />
            </div>
            <PlayEmbed {urls} />
          </section>

          <section class="panel health" aria-label="Status">
            <div class="h-top">
              <div class="h-status">
                <span class="chip-st st-{row.status}"><StatusMark status={row.status} size={11} /></span>
                {#if row.status === 'onair' && row.online_since_ms}
                  <span class="t-small num">for {duration((live.now - row.online_since_ms) / 1000)}</span>
                {/if}
                <CaBadge ca={row.ca} />
                <QualityBadge quality={row.quality} />
              </div>
            </div>
            {#if row.issue}<p class="issue">{capital(row.issue)}. Check the source or switch to a backup input.</p>{/if}

            <dl class="facts">
              <div>
                <dt>Bit rate</dt>
                <dd class="num">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}</dd>
              </div>
              <div>
                <dt>Uptime</dt>
                <dd class="num">{row.status === 'onair' && row.online_since_ms ? duration((live.now - row.online_since_ms) / 1000) : '-'}</dd>
              </div>
              <div>
                <dt>Clients</dt>
                <dd class="num">{int(row.sessions)} <span class="t-small">{row.outputs_running} of {row.outputs_total} outputs running</span></dd>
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
                <dt>CC errors</dt>
                <dd class="num" class:bad={row.cc_errors_1m > 0}>{int(row.cc_errors_1m)} <span class="t-small">last minute, {int(row.cc_errors)} total</span></dd>
              </div>
              <div>
                <dt>Restarts</dt>
                <dd class="num" class:warn={row.restarts > 0}>{int(row.restarts)} <span class="t-small">{row.scrambled ? 'scrambled' : 'not scrambled'}</span></dd>
              </div>
            </dl>

            <div class="media">
              <div class="mbox">
                <h3>Input media info</h3>
                {#each inputMedia as line (line)}<div class="mono">{line}</div>{:else}<div class="t-small">{detail ? 'No tracks seen.' : 'Loading.'}</div>{/each}
              </div>
              <div class="mbox">
                <h3>Output media info</h3>
                {#each outputMedia as line (line)}<div class="mono">{line}</div>{:else}<div class="t-small">{detail ? 'No tracks seen.' : 'Loading.'}</div>{/each}
              </div>
            </div>

            <div class="h-chart">
              <div class="t-label">Input and output bit rate, last 10 minutes</div>
              <Chart
                times={hist?.times ?? []}
                series={rateHistory}
                domain={histDomain}
                height={130}
                left={{ kind: 'rate' }}
                empty="Collecting samples while this page is open."
                label="Bit rate of the outgoing stream and the input on air, last 10 minutes"
              />
            </div>
          </section>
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
      {@render settingsOnly(moreSettings)}
    {:else if tab === 'inputs'}
      {#snippet inputEntry(item: Record<string, unknown>)}
        {#if detail}
          <InputStatus input={liveInput(item)} automatic={detail.backup.automatic} busy={switching !== null} onselect={(i) => selectInput(i)} />
          <StableLine stable={liveInput(item)?.stable} fetch={liveInput(item)?.fetch} />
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
          {#each detail.inputs.filter((i) => i.t2mi) as input (input.id)}
            {#if input.t2mi}<T2miPanel t2mi={input.t2mi} subject="input {input.id}" />{/if}
          {/each}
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
        {#if !creating}<PlayUrls {urls} outputs={detail?.outputs ?? []} />{/if}
        <SettingsPanel title="Outputs">
          <Field node={s.props.outputs} bind:value={s.draft.outputs} path="outputs" label="Outputs" headless entry={creating ? undefined : outputEntry} />
        </SettingsPanel>
        <ForwardPanel {s} pids={detail?.output_analyzer.pids ?? []} config={live.configRaw} />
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
        <SettingsPanel title="Access" intro="Who may watch this stream. Without an override the global access policy applies.">
          <Field node={s.props.play} bind:value={s.draft.play} path="play" label="Override the access policy for this stream" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(accessBody)}
    {:else if tab === 'cas'}
      {#snippet casBody()}
        {#if detail?.scramble}<ScramblePanel s={detail.scramble} title="Simulcrypt scrambling" />{/if}
        <SettingsPanel
          title="Scrambling"
          intro="Scramble this stream with one or more CA systems from cas[]. Every output of the stream is scrambled, so HLS, DASH and preview outputs are not possible while this is set."
        >
          <Field node={s.props.scramble} bind:value={s.draft.scramble} path="scramble" label="Simulcrypt scrambling" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(casBody)}
    {:else if tab === 'dvr'}
      {#snippet dvrBody()}
        {#if !creating && watched}<DvrPanel stream={watched} name={row?.name ?? watched} />{/if}
        <SettingsPanel
          title="Recording"
          intro="Record the outgoing stream into an archive on disk. Set how long to keep it, how large it may grow, or both; the oldest recordings go first. Changing this restarts only the recorder."
        >
          <Field node={s.props.dvr} bind:value={s.draft.dvr} path="dvr" label="Record this stream (DVR)" />
        </SettingsPanel>
      {/snippet}
      {@render settingsOnly(dvrBody)}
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

    <EditBar {s} createLabel="Create" remove={auth.canAdmin && live.canEditConfig ? removeBtn : undefined} />
  {/if}
</div>

<style>
  .context {
    margin: 2px 0 0;
    color: var(--muted);
  }
  .usedin {
    margin-top: 3px;
  }
  .idline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px 8px;
    color: var(--muted);
  }
  .dup {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    margin-left: 6px;
    color: var(--accent);
    text-decoration: none;
  }
  .dup:hover {
    text-decoration: underline;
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
  .fgrid.top {
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
  }
  .hero {
    display: grid;
    grid-template-columns: minmax(300px, 520px) minmax(0, 1fr);
    gap: 16px;
    align-items: start;
  }
  .ctl {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px 16px 16px;
  }
  .ctl-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .mode {
    margin-left: auto;
  }
  .mode button:disabled {
    cursor: default;
    opacity: 0.6;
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
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
  }
  .chip-st {
    display: inline-flex;
    align-items: center;
    padding: 3px 11px;
    border: 1px solid var(--line);
    border-radius: 999px;
    font-size: 14px;
    font-weight: 600;
  }
  .chip-st.st-onair {
    border-color: color-mix(in srgb, var(--onair) 45%, var(--line));
    background: color-mix(in srgb, var(--onair) 8%, var(--surface));
  }
  .chip-st.st-error {
    border-color: color-mix(in srgb, var(--alarm) 45%, var(--line));
    background: color-mix(in srgb, var(--alarm) 7%, var(--surface));
  }
  .chip-st.st-starting {
    border-color: color-mix(in srgb, var(--caution) 45%, var(--line));
    background: color-mix(in srgb, var(--caution) 8%, var(--surface));
  }
  .issue {
    margin: 0;
    color: var(--alarm);
    font-weight: 500;
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px 20px;
    margin: 0;
    padding: 10px 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .facts dt {
    color: var(--muted);
    font-size: 12.5px;
    font-weight: 500;
  }
  .facts dd {
    margin: 1px 0 0;
    font-size: 15px;
    font-weight: 600;
  }
  .facts dd .t-small {
    font-weight: 400;
  }
  .media {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 12px;
  }
  .mbox {
    min-width: 0;
    padding: 9px 12px;
    border: 1px solid var(--line);
    border-radius: 5px;
    background: var(--surface-2);
    font-size: 12.5px;
    line-height: 1.55;
  }
  .mbox h3 {
    margin: 0 0 3px;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--muted);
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
