<script lang="ts">
  // One stream in detail. The headline numbers come from the live WebSocket; the detail
  // (inputs, outputs, analysis, sessions) is polled once a second.
  import type { AnalyzerInfo, PidKind, PsiTree, StreamStatus } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { bitrate, bytes, capital, dateTime, duration, hex, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { streamHref, streamTabs, type StreamTab } from '../lib/router.svelte';
  import { kindLabel } from '../lib/streamcfg';
  import { toasts } from '../lib/toast.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import LogView from '../lib/components/LogView.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import PreviewFrame from '../lib/components/PreviewFrame.svelte';
  import SignalChain from '../lib/components/SignalChain.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Switch from '../lib/components/Switch.svelte';
  import Tabs from '../lib/components/Tabs.svelte';

  let { id, tab }: { id: string; tab: StreamTab } = $props();

  let detail = $state<StreamStatus | null>(null);
  let failure = $state<string | null>(null);
  let missing = $state(false);
  let restarting = $state(false);
  /** Which analyzer the Analysis tab shows: "out" or an input id. */
  let source = $state('out');
  /** Output bit rates derived from the byte counters of two polls. */
  let outputRates = $state<Record<string, number>>({});

  const row = $derived(live.rows[id] ?? detail?.summary ?? null);
  const cfg = $derived(live.streamConfig[id]);

  $effect(() => {
    const streamId = id;
    let alive = true;
    let timer: number | undefined;
    let previous: { at: number; bytes: Record<string, number> } | null = null;

    async function poll() {
      try {
        const next = await api.get<StreamStatus>(`/streams/${encodeURIComponent(streamId)}/status`);
        if (!alive) return;
        const at = Date.now();
        const counters: Record<string, number> = {};
        const rates: Record<string, number> = {};
        for (const o of next.outputs) {
          counters[o.id] = o.bytes;
          const before = previous?.bytes[o.id];
          if (previous && before !== undefined && at > previous.at && o.bytes >= before) {
            rates[o.id] = ((o.bytes - before) * 8 * 1000) / (at - previous.at);
          }
        }
        previous = { at, bytes: counters };
        outputRates = rates;
        detail = next;
        failure = null;
        missing = false;
      } catch (e) {
        if (!alive) return;
        if (e instanceof ApiFailure && e.status === 404) missing = true;
        else failure = errorText(e);
      }
      if (alive) timer = window.setTimeout(poll, 1000);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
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

  async function closeSession(sessionId: number) {
    try {
      await api.delete(`/sessions/${sessionId}`);
      toasts.show('ok', `Session ${sessionId} closed.`);
    } catch (e) {
      toasts.show('bad', `Session not closed: ${errorText(e)}`);
    }
  }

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
  const pidTotal = $derived(analyzer ? Math.max(analyzer.bitrate_bps, 1) : 1);
  const codecOf = $derived.by(() => {
    const map = new Map<number, { codec: string; language: string | null }>();
    for (const p of analyzer?.psi?.programs ?? []) {
      for (const es of p.streams) map.set(es.pid, { codec: es.codec, language: es.language ?? null });
    }
    return map;
  });

  const kindColor: Record<PidKind, string> = {
    video: 'var(--accent)',
    audio: 'var(--onair)',
    subtitle: 'var(--caution)',
    teletext: 'var(--caution)',
    data: 'var(--muted)',
    psi: 'var(--series2)',
    null: 'var(--line)',
    unknown: 'var(--muted)',
  };
  const kindName: Record<PidKind, string> = {
    video: 'Video',
    audio: 'Audio',
    subtitle: 'Subtitles',
    teletext: 'Teletext',
    data: 'Data',
    psi: 'PSI',
    null: 'Null packets',
    unknown: 'Unknown',
  };

  const outputText = {
    running: 'Online',
    failed: 'Error',
    starting: 'Waiting',
    idle: 'Idle, no viewers',
    stopped: 'Stopped',
    disabled: 'Off',
  } as const;

  const priority = $derived.by(() => {
    if (!detail || !row?.active_input) return null;
    const activeId = row.active_input.id;
    const input = detail.inputs.find((i) => i.id === activeId);
    return input ? { index: input.priority - 1, total: detail.inputs.length } : null;
  });

  const configText = $derived(cfg ? JSON.stringify(cfg, null, 2) : '');
</script>

{#snippet psiTree(psi: PsiTree)}
  <ul class="psi mono">
    <li>
      <strong>PAT</strong>
      <span class="muted">transport stream {psi.transport_stream_id}, version {psi.version}{psi.network_pid != null ? `, NIT PID ${hex(psi.network_pid)}` : ''}</span>
      <ul>
        {#each psi.programs as p (p.program_number)}
          <li>
            <strong>Program {p.program_number}</strong>
            <span class="muted">
              PMT {hex(p.pmt_pid)}{#if p.pmt_seen}, version {p.version}, PCR {hex(p.pcr_pid ?? 0)}{:else}, PMT not received yet{/if}
            </span>
            <ul>
              {#each p.streams as es (es.pid)}
                <li>
                  <span class="dot" style:background={kindColor[es.kind]}></span>
                  {hex(es.pid)}
                  <span class="sans">{es.codec}</span>
                  <span class="muted">type 0x{es.stream_type.toString(16).toUpperCase().padStart(2, '0')}{es.language ? `, ${es.language}` : ''}</span>
                </li>
              {/each}
            </ul>
          </li>
        {:else}
          <li class="muted">No programs in the PAT</li>
        {/each}
      </ul>
    </li>
  </ul>
{/snippet}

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
          <p class="t-small pnote">Live preview comes in phase 3.</p>
        </div>

        <div class="panel health">
          <div class="h-top">
            <div class="h-status">
              <span class="st"><StatusMark status={row.status} size={13} /></span>
              {#if row.status === 'onair' && row.online_since_ms}
                <span class="t-small num">for {duration((live.now - row.online_since_ms) / 1000)}</span>
              {/if}
            </div>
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
          <span>Stream config, read-only</span>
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
      <p class="t-small">Editing the config comes in phase 3. Until then, edit the config file and reload it on the Config page.</p>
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
    {:else if tab === 'outputs'}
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
            <span>Sync errors <strong class:bad={analyzer.sync_errors > 0}>{int(analyzer.sync_errors)}</strong></span>
            <span>TEI <strong class:bad={analyzer.tei_errors > 0}>{int(analyzer.tei_errors)}</strong></span>
            <span>
              {#if analyzer.onair}<strong class="ok">Online</strong>{:else}<strong class="bad">No signal</strong>{/if}
              {#if analyzer.scrambled}<strong class="warn">Scrambled</strong>{/if}
            </span>
          </div>
          <div class="split">
            <div class="scroll tracks">
              <table class="tbl">
                <thead>
                  <tr><th>PID</th><th>Type</th><th>Codec</th><th>Language</th><th class="r">Bit rate</th><th class="bar"></th><th class="r">CC errors</th><th>Scrambled</th></tr>
                </thead>
                <tbody>
                  {#each analyzer.pids as p (p.pid)}
                    {@const es = codecOf.get(p.pid)}
                    <tr>
                      <td class="mono nowrap">{hex(p.pid)} <span class="muted">({p.pid})</span></td>
                      <td><span class="dot" style:background={kindColor[p.kind]}></span>{kindName[p.kind]}<div class="t-small">{p.label}</div></td>
                      <td>{es?.codec ?? '-'}</td>
                      <td>{es?.language ?? '-'}</td>
                      <td class="r num">{p.pid === 0x1fff ? '' : bitrate(p.bitrate_bps)}</td>
                      <td class="bar">
                        <span class="track"><span style:width="{Math.min(100, (p.bitrate_bps / pidTotal) * 100)}%" style:background={kindColor[p.kind]}></span></span>
                      </td>
                      <td class="r num" class:bad={p.cc_errors > 0} class:muted={p.cc_errors === 0}>{int(p.cc_errors)}</td>
                      <td>{#if p.scrambled}<span class="warn">Yes</span>{:else}<span class="muted">No</span>{/if}</td>
                    </tr>
                  {:else}
                    <tr><td colspan="8" class="empty">No packets received yet.</td></tr>
                  {/each}
                </tbody>
              </table>
            </div>
            <div class="psibox">
              <div class="t-label">PAT and PMT</div>
              {#if analyzer.psi}
                {@render psiTree(analyzer.psi)}
              {:else}
                <p class="muted">No PAT received yet.</p>
              {/if}
            </div>
          </div>
        {/if}
      </div>
    {:else if tab === 'sessions'}
      <div class="panel scroll">
        <table class="tbl">
          <thead>
            <tr><th>Client</th><th>Output</th><th>Player</th><th class="r">Duration</th><th class="r">Sent</th><th class="r">Missed</th><th class="r">Action</th></tr>
          </thead>
          <tbody>
            {#each detail.sessions as s (s.id)}
              <tr>
                <td class="mono">{s.remote ?? '-'}</td>
                <td class="mono">{s.output}</td>
                <td class="ua muted" title={s.user_agent ?? ''}>{s.user_agent ?? '-'}</td>
                <td class="r num" title={dateTime(s.started_at_ms)}>{duration(s.age_s)}</td>
                <td class="r num">{bytes(s.bytes_sent)}</td>
                <td class="r num" class:bad={s.dropped_chunks > 0}>{int(s.dropped_chunks)}</td>
                <td class="r"><ConfirmButton label="Close session" confirmText="Close session?" danger small onconfirm={() => closeSession(s.id)} /></td>
              </tr>
            {:else}
              <tr><td colspan="7" class="empty">No one is watching this stream right now.</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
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
    text-decoration: underline;
  }
  .title {
    font-size: 36px;
    font-weight: 700;
    line-height: 1.1;
    letter-spacing: 0.005em;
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
  .pnote {
    margin: 6px 0 0;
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
  .ua {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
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
  .split {
    display: grid;
    grid-template-columns: minmax(0, 3fr) minmax(0, 2fr);
  }
  .tracks {
    border-right: 1px solid var(--line);
  }
  .psibox {
    padding: 12px 16px;
    overflow-x: auto;
  }
  .nowrap {
    white-space: nowrap;
  }
  .dot {
    display: inline-block;
    width: 9px;
    height: 9px;
    margin-right: 7px;
    border-radius: 50%;
  }
  .bar {
    width: 110px;
  }
  .track {
    display: block;
    height: 6px;
    border-radius: 3px;
    background: var(--surface-2);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
  }
  .psi,
  .psi ul {
    margin: 0;
    padding: 0;
    list-style: none;
    line-height: 1.9;
  }
  .psi ul {
    margin-left: 14px;
    padding-left: 12px;
    border-left: 1px solid var(--line);
  }
  .sans {
    font-family: var(--font-sans);
    font-size: 13.5px;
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
    .split {
      grid-template-columns: minmax(0, 1fr);
    }
    .tracks {
      border-right: 0;
      border-bottom: 1px solid var(--line);
    }
  }
</style>
