<script lang="ts">
  // Analysis of one stream: the PID table with bit rate and continuity errors per PID, the PSI/SI
  // tree, the numbers of the transport stream, subtitle tracks, SCTE-35 cues and the error charts,
  // for the outgoing stream or any input. Two more views: the log of this stream, and the debug
  // tools (shown when the server has them).
  import type { AnalyzerInfo, PsiDetail, SubtitleTrackRow } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { bitrate, int } from '../../lib/format';
  import { features } from '../../lib/features.svelte';
  import { OUT_SIDE, live } from '../../lib/live.svelte';
  import { router, streamHref } from '../../lib/router.svelte';
  import { analysisSources, partQuery } from '../../lib/transcode/inline';
  import Chart from '../../lib/components/Chart.svelte';
  import LogView from '../../lib/components/LogView.svelte';
  import PidTable from '../../lib/components/PidTable.svelte';
  import PsiTreeView from '../../lib/components/PsiTreeView.svelte';
  import Scte35Cues from '../../lib/components/Scte35Cues.svelte';
  import DebugTools from './DebugTools.svelte';
  import type { StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const detail = $derived(st.detail);

  const view = $derived(router.streamView === 'log' ? 'log' : router.streamView === 'debug' ? 'debug' : 'analysis');
  const hasDebug = $derived(features.has('probe') === true || features.has('capture') === true || features.has('ecm') === true);
  $effect(() => {
    void features.detect('probe');
    void features.detect('ecm', st.id);
    void features.detect('capture', st.id);
  });

  /** Which analyzer is shown: "out", an input id or, on a stream that is transcoded, `part:<part>`. */
  let source = $state('out');
  /**
   * A stream that is transcoded has more places to look: the inputs as they arrive, the picture
   * before the transcoder and the picture after it, one for each rendition (the first is the
   * outgoing stream itself).
   */
  const sources = $derived(
    detail && (detail.parts ?? []).length > 0
      ? analysisSources(
          detail.parts ?? [],
          detail.inputs.filter((i) => i.analyzer).map((i) => i.id),
        )
      : null,
  );
  const part = $derived(sources?.find((x) => x.key === source));

  // The analyzers of a part other than the outgoing stream are read over REST while they are shown.
  let partAnalyzer = $state.raw<AnalyzerInfo | null>(null);
  let partTree = $state.raw<PsiDetail | null | undefined>(undefined);
  $effect(() => {
    const query = partQuery(part);
    if (query === '') {
      partAnalyzer = null;
      partTree = undefined;
      return;
    }
    let alive = true;
    let timer: number | undefined;
    const base = `/streams/${encodeURIComponent(st.id)}`;
    async function poll() {
      try {
        const [pids, psi] = await Promise.all([api.get<{ analyzer: AnalyzerInfo }>(`${base}/pids${query}`), api.get<{ tree?: PsiDetail | null }>(`${base}/psi${query}`)]);
        if (!alive) return;
        partAnalyzer = pids.analyzer;
        partTree = psi.tree ?? null;
      } catch {
        // The last numbers stay on screen; the next poll tries again.
      }
      if (alive) timer = window.setTimeout(() => void poll(), 2000);
    }
    partAnalyzer = null;
    partTree = undefined;
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  const analyzer = $derived.by((): AnalyzerInfo | null => {
    if (!detail) return null;
    if (part?.part) return partAnalyzer;
    if (source === 'out') return detail.output_analyzer;
    return detail.inputs.find((i) => i.id === source)?.analyzer ?? detail.output_analyzer;
  });
  $effect(() => {
    if (!detail || source === 'out') return;
    const known = sources ? sources.some((x) => x.key === source) : detail.inputs.some((i) => i.id === source && i.analyzer);
    if (!known) source = 'out';
  });
  const pidTotal = $derived(analyzer ? Math.max(analyzer.bitrate_bps, 1) : 1);
  const tree = $derived(part?.part ? partTree : live.psi[st.id]?.[source === 'out' ? OUT_SIDE : source]);

  const ms = (us: number) => `${(us / 1000).toFixed(1)} ms`;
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
</script>

<div class="an">
<div class="views" role="group" aria-label="Analysis views">
  <a class:on={view === 'analysis'} href={streamHref(st.id, 'analysis')} aria-current={view === 'analysis' ? 'page' : undefined}>Streams</a>
  <a class:on={view === 'log'} href={streamHref(st.id, 'analysis', 'log')} aria-current={view === 'log' ? 'page' : undefined}>Log</a>
  {#if hasDebug}<a class:on={view === 'debug'} href={streamHref(st.id, 'analysis', 'debug')} aria-current={view === 'debug' ? 'page' : undefined}>Debug tools</a>{/if}
</div>

{#if view === 'log'}
  <LogView stream={st.id} height="calc(100vh - 340px)" />
{:else if view === 'debug'}
  <DebugTools {st} />
{:else if !detail}
  <p class="t-meta">{st.failure ? 'Details are not available.' : 'Loading details.'}</p>
{:else}
  <div class="bar">
    <span class="t-label">Analysis of</span>
    <div class="seg" role="group" aria-label="Analyzer source">
      {#if sources}
        {#each sources as x (x.key)}
          <button type="button" aria-pressed={source === x.key} onclick={() => (source = x.key)}>{x.label}</button>
        {/each}
      {:else}
        <button type="button" aria-pressed={source === 'out'} onclick={() => (source = 'out')}>Outgoing stream</button>
        {#each detail.inputs.filter((i) => i.analyzer) as input (input.id)}
          <button type="button" aria-pressed={source === input.id} onclick={() => (source = input.id)}>Input {input.id}</button>
        {/each}
      {/if}
    </div>
  </div>

  {#if analyzer}
    <dl class="nums num">
      <div><dt>Bit rate</dt><dd>{bitrate(analyzer.bitrate_bps)}</dd></div>
      <div><dt>Packets</dt><dd>{int(analyzer.packets)}</dd></div>
      <div><dt>CC errors</dt><dd class:bad={analyzer.cc_errors > 0}>{int(analyzer.cc_errors)}</dd></div>
      <div title="PES start code and length errors"><dt>PES errors</dt><dd class:bad={analyzer.pes_start_errors + analyzer.pes_length_errors > 0}>{int(analyzer.pes_start_errors + analyzer.pes_length_errors)}</dd></div>
      <div title="PCR jumps without discontinuity indicator"><dt>PCR jumps</dt><dd class:bad={analyzer.pcr_discontinuities > 0}>{int(analyzer.pcr_discontinuities)}</dd></div>
      <div title="Largest PCR jitter of any PID in the last second, an estimate against arrival time"><dt>PCR jitter</dt><dd>{ms(analyzer.pcr_jitter_us)}</dd></div>
      <div><dt>Sync errors</dt><dd class:bad={analyzer.sync_errors > 0}>{int(analyzer.sync_errors)}</dd></div>
      <div><dt>TEI</dt><dd class:bad={analyzer.tei_errors > 0}>{int(analyzer.tei_errors)}</dd></div>
      <div>
        <dt>Signal</dt>
        <dd>
          {#if analyzer.onair}<span class="ok">Online</span>{:else}<span class="bad">No signal</span>{/if}
          {#if analyzer.scrambled}<span class="warn"> Scrambled</span>{/if}
        </dd>
      </div>
    </dl>

    {#if (analyzer.subtitles ?? []).length > 0}
      <div class="subs" aria-label="Subtitle tracks">
        <span class="t-label">Subtitles</span>
        {#each analyzer.subtitles ?? [] as sub (`${sub.kind}-${sub.pid}-${sub.page ?? ''}-${sub.channel ?? ''}`)}
          <span class="subtrack" title={sub.convertible ? 'HLS and DASH outputs can offer this track as text' : 'Passed through in TS outputs; not converted to text'}>
            <strong>{subtitleName(sub)}</strong>
            {#if sub.language}<span class="num">{sub.language}</span>{/if}
            {#if sub.hearing_impaired}<span>hard of hearing</span>{/if}
            <span class="num muted">PID {sub.pid}</span>
            <span class:muted={!sub.convertible}>{sub.convertible ? (sub.kind === 'dvb_subtitle' ? 'text (OCR)' : 'text') : 'passthrough'}</span>
            {#if sub.kind === 'dvb_subtitle' && sub.ocr}
              {@const ocr = sub.ocr}
              <span class="ocr" class:ok={ocr.status === 'active'} class:muted={ocr.status === 'off'} class:warn={ocr.status.startsWith('unavailable')} title={`OCR ${ocr.status}`}>
                {ocr.status === 'active' ? 'OCR active' : ocr.status === 'off' ? 'OCR off' : 'OCR unavailable'}
              </span>
              {#if ocr.status === 'active'}
                {#if ocr.last_text}<span class="ocrtext" title={ocr.last_text}>{ocr.last_text}</span>{/if}
                <span class="num muted" title="Average and last recognition time">avg {ocr.average_us != null ? (ocr.average_us / 1000).toFixed(1) : '-'} ms, last {ocr.last_us != null ? (ocr.last_us / 1000).toFixed(1) : '-'} ms</span>
                <span class="num muted" title="Recognised, reused (cache or repeat), skipped (workers busy)">{int(ocr.events)} recognised, {int(ocr.reused)} reused, {int(ocr.skipped)} skipped</span>
              {/if}
            {/if}
          </span>
        {/each}
      </div>
    {/if}

    <div class="split">
      <div class="scroll tracks"><PidTable pids={analyzer.pids} total={pidTotal} /></div>
      <div class="psibox">
        <h3 class="t-label">PSI/SI tree</h3>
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

  {#if source === 'out'}<Scte35Cues streamId={st.id} events={st.events} />{/if}

  <div class="charts">
    <section>
      <h3 class="t-label">Bit rate, last 10 minutes</h3>
      <Chart times={st.hist?.times ?? []} series={st.rateHistory} domain={st.histDomain} height={170} left={{ kind: 'rate' }} empty="Collecting samples while this page is open." label="Bit rate of the outgoing stream and the input on air, last 10 minutes" />
    </section>
    <section>
      <h3 class="t-label">Errors per second, last 10 minutes</h3>
      <Chart times={st.hist?.times ?? []} series={st.errorHistory} domain={st.histDomain} height={170} left={{ kind: 'count', minTop: 2 }} empty="Collecting samples while this page is open." label="CC errors, PES errors and PCR jumps of the outgoing stream per second, last 10 minutes" />
    </section>
  </div>
{/if}
</div>

<style>
  .an {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .views {
    display: inline-flex;
    align-self: flex-start;
    gap: var(--s-1);
    padding: 3px;
    border-radius: var(--r-control);
    background: var(--frame-bg);
  }
  .views a {
    padding: 5px var(--s-3);
    border-radius: 4px;
    color: var(--ink-2);
    text-decoration: none;
    font-weight: 500;
  }
  .views a.on {
    background: var(--paper);
    color: var(--ink);
    box-shadow: 0 1px 2px rgb(20 50 94 / 0.12);
  }
  .views a:focus-visible {
    outline: 2px solid var(--navy);
  }
  .bar {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
  }
  .nums {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-6);
    margin: 0;
    padding: var(--s-3) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .nums dt {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .nums dd {
    margin: 0;
    font-weight: 600;
  }
  .bad {
    color: var(--alarm);
  }
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--warn);
  }
  .muted {
    color: var(--ink-2);
  }
  .subs {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-4);
    align-items: baseline;
  }
  .subtrack {
    display: inline-flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
    min-width: 0;
    max-width: 100%;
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
    gap: var(--s-5);
  }
  .scroll {
    overflow-x: auto;
  }
  .psibox {
    overflow-x: auto;
  }
  h3 {
    margin: 0 0 var(--s-2);
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-5);
  }
  @media (max-width: 1100px) {
    .split,
    .charts {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
