<script lang="ts">
  // One stream in detail. The first load comes from `GET /streams/{id}/status`; after that
  // everything is live over the WebSocket: the topic `stream:<id>` brings the detail every
  // second and the PSI/SI trees when they change, `stream.event` the failover events. The
  // Sessions tab reads the live session list.
  import type { AnalyzerInfo, StreamStatus, SubtitleTrackRow } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { berText, snrText, STATE_META } from '../lib/adapters';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, bytes, capital, dateTime, duration, hex, int } from '../lib/format';
  import { DETAIL_KEEP, live, OUT_SIDE } from '../lib/live.svelte';
  import { adapterHref, editHref, muxHref, newStreamHref, streamHref, streamTabs, type StreamTab } from '../lib/router.svelte';
  import { usedIn } from '../lib/muxcfg';
  import { deleteStream, setStreamEnabled, switchReason } from '../lib/streamactions';
  import { kindLabel } from '../lib/streamcfg';
  import { toasts } from '../lib/toast.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import DescramblePanel from '../lib/components/DescramblePanel.svelte';
  import ScramblePanel from '../lib/components/ScramblePanel.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import LogView from '../lib/components/LogView.svelte';
  import NowNext from '../lib/components/NowNext.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PidTable from '../lib/components/PidTable.svelte';
  import PsiTreeView from '../lib/components/PsiTreeView.svelte';
  import PictureControl from '../lib/components/PictureControl.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import SessionsTable from '../lib/components/SessionsTable.svelte';
  import SignalChain from '../lib/components/SignalChain.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { id, tab }: { id: string; tab: StreamTab } = $props();

  /** The first load over REST; replaced by the live detail as soon as it arrives. */
  let loaded = $state<StreamStatus | null>(null);
  const detail = $derived(live.details[id] ?? loaded);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  let removing = $state(false);
  /** Which analyzer the Analysis tab shows: "out" or an input id. */
  let source = $state('out');
  /** Output bit rates derived from the byte counters of two polls. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(live.rows[id] ?? detail?.summary ?? null);

  // DVB inputs show the state of their adapter; the adapter list topic is only open while there is one.
  const hasDvb = $derived(detail?.inputs.some((i) => i.adapter) ?? false);
  $effect(() => {
    if (!hasDvb) return;
    live.watchAdapters();
    return () => live.unwatchAdapters();
  });
  /** The multiplexes that carry a service of this stream. */
  const used = $derived(usedIn(live.muxConfig, id));
  const cfg = $derived(live.streamConfig[id]);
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
    if (missing && live.rows[id] && reload < 3) reload += 1;
  });

  $effect(() => {
    const streamId = id;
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
    const d = live.details[id];
    const at = live.detailAt[id];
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
      await api.post(`/streams/${encodeURIComponent(id)}/restart`);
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
      await api.post(`/streams/${encodeURIComponent(id)}/input`, input === null ? { auto: true } : { input });
      toasts.show('ok', input === null ? 'Automatic input selection is on.' : `Switching to input ${input}.`);
    } catch (e) {
      toasts.show('bad', `Input not switched: ${errorText(e)}`);
    } finally {
      switching = null;
    }
  }

  const healthText: Record<string, string> = {
    stopped: 'Not running',
    starting: 'Starting',
    healthy: 'Healthy',
    unhealthy: 'Unavailable',
  };

  // The 60 second bit rate chart, from the per-second samples the socket keeps.
  const sparkValues = $derived(live.spark[id] ?? []);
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
  const tree = $derived(live.psi[id]?.[source === 'out' ? OUT_SIDE : source]);
  /** A side that stopped running falls back to the outgoing stream. */
  $effect(() => {
    if (detail && source !== 'out' && !detail.inputs.some((i) => i.id === source && i.analyzer)) source = 'out';
  });

  // Ten minutes of history, kept in the browser while the page is open.
  const hist = $derived(live.detailHistory[id]);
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

  const events = $derived(live.events[id] ?? []);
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
  };

  /** Microseconds as milliseconds with one decimal. */
  function ms(us: number): string {
    return `${(us / 1000).toFixed(1)} ms`;
  }

  const outputText = {
    running: 'Online',
    failed: 'Error',
    starting: 'Waiting',
    idle: 'Idle, no viewers',
    stopped: 'Stopped',
    unavailable: 'Not available',
    unsupported_codec: 'Unsupported codec',
    disabled: 'Off',
  } as const;

  const priority = $derived.by(() => {
    if (!detail || !row?.active_input) return null;
    const activeId = row.active_input.id;
    const input = detail.inputs.find((i) => i.id === activeId);
    return input ? { index: input.priority - 1, total: detail.inputs.length } : null;
  });

  const configText = $derived(cfg ? JSON.stringify(cfg, null, 2) : '');

  async function remove() {
    if (!row) return;
    removing = true;
    const done = await deleteStream(id, row.name);
    removing = false;
    if (done) window.location.hash = '#/streams';
  }
</script>

{#snippet crumb()}
  <a href="#/streams" class="back"><Icon name="back" size={14} /> All streams</a>
{/snippet}

{#snippet lead()}
  {#if row}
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
      <div class="edits" role="group" aria-label="Edit this stream">
        <span class="onoff">
          <Switch
            checked={row.enabled}
            label="Turn this stream {row.enabled ? 'off' : 'on'}"
            disabledReason={switchReason()}
            onchange={(next) => void setStreamEnabled(id, row.name, next)}
          />
          <span class="t-label">{row.enabled ? 'On' : 'Off'}</span>
        </span>
        {#if !auth.canAdmin}
          <!-- Operators can only turn streams on and off. -->
        {:else if live.canEditConfig}
          <a class="btn" href={editHref(id)}><Icon name="edit" size={15} /> Edit</a>
          <a class="btn" href={newStreamHref(id)}><Icon name="copy" size={15} /> Duplicate</a>
          <ConfirmButton
            label="Delete"
            confirmText="Delete this stream from the config?"
            danger
            busy={removing}
            onconfirm={remove}
          >
            {#snippet icon()}<Icon name="trash" size={15} />{/snippet}
          </ConfirmButton>
        {:else}
          <span class="t-small" role="note">The configuration is read-only on this server, so this stream cannot be edited here.</span>
        {/if}
      </div>
    {/if}
  {:else}
    <h1 class="title display">{id}</h1>
  {/if}
{/snippet}

{#snippet tabsRow()}
  <Tabs
    items={streamTabs.map((t) => ({
      ...t,
      count: t.key === 'sessions' ? (row?.sessions ?? 0) : undefined,
    }))}
    current={tab}
    href={(k) => streamHref(id, k)}
    label="Stream sections"
  />
{/snippet}

<PageHeader {crumb} lead={missing ? undefined : lead} title={missing ? id : undefined} tabs={missing ? undefined : tabsRow} />

<div class="pg" class:stale={live.stale}>
  {#if missing}
    <div class="panel gone">
      <strong>The stream <span class="mono">{id}</span> does not exist.</strong>
      <span class="muted">It may have been removed from the config. Go back to the stream list to pick another one.</span>
    </div>
  {:else if !row && !detail}
    <div class="panel gone muted">{failure ?? 'Loading stream.'}</div>
  {:else if row}
    {#if failure}
      <div class="panel warnbox">Could not load the details: {failure}. Check that gammity is still running.</div>
    {/if}

    {#if tab === 'overview'}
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

      {#if detail}
        {#if detail.warnings.length > 0}
          <div class="panel warnbox">
            <strong>Check the config:</strong>
            <ul>
              {#each detail.warnings as w (w)}<li>{w}</li>{/each}
            </ul>
          </div>
        {/if}
        <div class="panel chainbox">
          <div class="panel-head">Signal chain</div>
          <div class="chainpad">
            <SignalChain {row} {detail} {cfg} {outputRates} spark={sparkValues} />
          </div>
        </div>
      {:else if !failure}
        <div class="panel gone muted">Loading the signal chain.</div>
      {/if}
    {:else if tab === 'logs'}
      <LogView stream={id} height="calc(100vh - 330px)" />
    {:else if tab === 'config'}
      <div class="panel">
        <div class="panel-head">
          <span>Stream config, secrets hidden</span>
          <button type="button" class="btn small copy" onclick={() => void navigator.clipboard?.writeText(configText)}>
            <Icon name="copy" size={14} /> Copy
          </button>
        </div>
        {#if cfg}
          <pre class="json">{configText}</pre>
        {:else}
          <div class="gone muted">The config of this stream is not loaded yet.</div>
        {/if}
      </div>
      {#if live.canEditConfig}
        <p class="t-small">Secrets are hidden. <a href={editHref(id)}>Edit this stream</a> with the form, or change the whole config under Settings, Raw JSON.</p>
      {/if}
    {:else if !detail}
      <div class="panel gone muted">{failure ? 'Details are not available.' : 'Loading details.'}</div>
    {:else if tab === 'inputs'}
      <div class="panel failover">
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
            Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason} ({dateTime(detail.backup.last_switch.at_ms)}).
          {/if}
        </span>
      </div>
      <div class="panel scroll">
        <table class="tbl">
          <thead>
            <tr>
              <th>Input</th><th>Type</th><th>Address</th><th>Health</th><th>Signal</th><th class="r">Bit rate</th>
              <th class="r">CC errors</th><th class="r">Packets</th><th></th>
            </tr>
          </thead>
          <tbody>
            {#each detail.inputs as input (input.id)}
              <tr class:dim={!input.enabled}>
                <td>
                  <strong>{input.id}</strong>
                  <span class="t-small">Priority {input.priority}</span>
                  {#if input.active}<span class="badge">On air</span>{/if}
                </td>
                <td><span class="tag kind">{input.kind}</span></td>
                <td class="addr mono" title={input.target ?? ''}>{input.target ?? '-'}</td>
                <td>
                  <span
                    class:ok={input.health === 'healthy'}
                    class:bad={input.health === 'unhealthy'}
                    class:muted={input.health === 'stopped' || input.health === 'starting'}
                  >{healthText[input.health]}{input.health_reason ? ` (${input.health_reason.replace('_', ' ')})` : ''}</span>
                  {#if input.health_since_s != null && input.health !== 'stopped'}
                    <span class="t-small num">for {duration(input.health_since_s)}</span>
                  {/if}
                </td>
                <td>
                  {#if !input.enabled}
                    <span class="muted">Off</span>
                  {:else if input.adapter}
                    {@const ar = live.adapterRows[input.adapter]}
                    {#if ar}
                      <a class="adapter-state" href={adapterHref(input.adapter)} title="Open adapter {input.adapter}">
                        <AdapterStateMark state={ar.status.state} />
                        {#if ar.status.signal && STATE_META[ar.status.state] && ar.status.state !== 'disabled'}
                          <span class="t-small num">SNR {snrText(ar.status.signal)}, BER {berText(ar.status.signal.ber)}</span>
                        {/if}
                      </a>
                    {:else}
                      <a href={adapterHref(input.adapter)}>Adapter {input.adapter}</a>
                    {/if}
                    {#if input.error}<div class="bad t-small" title={input.error}>{input.error}</div>{/if}
                  {:else if input.error}
                    <span class="bad" title={input.error}>Error: {input.error}</span>
                  {:else if input.signal}
                    <span class="ok">Signal</span>
                  {:else}
                    <span class="bad">No signal</span>
                  {/if}
                </td>
                <td class="r num">{input.analyzer ? bitrate(input.analyzer.bitrate_bps) : '-'}</td>
                <td class="r num" class:bad={(input.analyzer?.cc_errors ?? 0) > 0}>{int(input.analyzer?.cc_errors ?? 0)}</td>
                <td class="r num muted">{int(input.analyzer?.packets ?? 0)}</td>
                <td class="r">
                  {#if input.enabled && !input.error && !(input.active && !detail.backup.automatic)}
                    <button
                      type="button"
                      class="btn small"
                      disabled={switching !== null || (input.active && detail.backup.automatic === false)}
                      onclick={() => selectInput(input.id)}
                      title="Put this input on air by hand; automatic selection stops until you turn it back on"
                    >Switch to this input</button>
                  {/if}
                </td>
              </tr>
            {:else}
              <tr><td colspan="9" class="empty">This stream has no inputs. Add one in the config file.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#each detail.inputs.filter((i) => i.descramble) as input (input.id)}
        {#if input.descramble}<DescramblePanel input={input.id} d={input.descramble} active={input.active} />{/if}
      {/each}
      <div class="panel events">
        <div class="panel-head">Events</div>
        {#if events.length > 0}
          <ol class="evlist">
            {#each events as e (`${e.at_ms}-${e.kind}-${e.input ?? ''}`)}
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
      </div>
    {:else if tab === 'outputs'}
      {#if detail?.scramble}<ScramblePanel s={detail.scramble} title="Simulcrypt scrambling" />{/if}
      <div class="panel scroll">
        <table class="tbl">
          <thead>
            <tr>
              <th>Output</th><th>Type</th><th>Address</th><th>Status</th><th class="r">Bit rate</th>
              <th class="r">Sent</th><th class="r">Missed</th><th class="r">Viewers</th>
            </tr>
          </thead>
          <tbody>
            {#each detail.outputs as o (o.id)}
              <tr class:dim={o.state === 'disabled'}>
                <td><strong>{o.id}</strong></td>
                <td><span class="tag kind">{kindLabel(o.kind)}</span></td>
                <td class="addr mono">{o.target ?? '-'}</td>
                <td>
                  <span class:ok={o.state === 'running'} class:bad={o.state === 'failed'} class:muted={o.state !== 'running' && o.state !== 'failed'}>{outputText[o.state]}</span>
                  {#if o.reason}<div class="bad small" title={o.reason}>{o.reason}</div>{/if}
                </td>
                <td class="r num">{o.state === 'running' && outputRates[o.id] !== undefined ? bitrate(outputRates[o.id]) : '-'}</td>
                <td class="r num muted">{bytes(o.bytes)}</td>
                <td class="r num" class:bad={o.dropped_chunks > 0}>{int(o.dropped_chunks)}</td>
                <td class="r num">{int(o.sessions)}</td>
              </tr>
            {:else}
              <tr><td colspan="8" class="empty">This stream has no outputs. Add one in the config file.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="t-small num">
        {int(detail.counters.input_packets)} packets in, {int(detail.counters.output_packets)} out,
        {int(detail.counters.input_lagged_chunks)} chunks missed, {int(detail.counters.starts)} starts, {int(detail.counters.panics)} panics.
      </p>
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
                    ? 'HLS and DASH outputs can offer this track as WebVTT'
                    : 'Passed through in TS outputs; not converted to text'}
                >
                  <strong>{subtitleName(s)}</strong>
                  {#if s.language}<span class="num">{s.language}</span>{/if}
                  {#if s.hearing_impaired}<span>hard of hearing</span>{/if}
                  <span class="num muted">PID {s.pid}</span>
                  <span class:muted={!s.convertible}>{s.convertible ? 'WebVTT' : 'passthrough'}</span>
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
      <SessionsTable streamId={id} />
    {/if}
  {/if}
</div>

<style>
  .adapter-state {
    display: flex;
    flex-direction: column;
    text-decoration: none;
    color: inherit;
  }
  .adapter-state:hover {
    text-decoration: underline;
  }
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
  .dim {
    opacity: 0.55;
  }
  .failover {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    margin-bottom: 12px;
  }
  .failover .t-small {
    flex: 1 1 260px;
  }
  .badge {
    margin-left: 6px;
    padding: 0 7px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--accent) 14%, var(--surface));
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
    line-height: 18px;
  }
  .addr {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .small {
    font-size: 12.5px;
    max-width: 24rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .empty {
    padding: 32px 16px !important;
    text-align: center;
    color: var(--muted);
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
    gap: 6px;
    align-items: baseline;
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
  .events {
    margin-top: 16px;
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
  .json {
    margin: 0;
    max-height: 64vh;
    overflow: auto;
    padding: 14px 16px;
    font-family: var(--font-mono);
    font-size: 12.5px;
    line-height: 1.55;
  }
  .copy {
    margin-left: auto;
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
</style>
