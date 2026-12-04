<script lang="ts">
  // Analysis of one stream: the PID table with bit rate and continuity errors per PID, the PSI/SI
  // tree, the numbers of the transport stream, the ETSI TR 101 290 report, subtitle tracks,
  // SCTE-35 cues and the error charts,
  // for the outgoing stream or any input. Two more views: the log of this stream, and the debug
  // tools (shown when the server has them).
  import type { AnalyzerInfo, PsiDetail, Tr101290Report } from '../../lib/api-types';
  import { api } from '../../lib/api';
  import { bitrate, int } from '../../lib/format';
  import { features } from '../../lib/features.svelte';
  import { OUT_SIDE, live } from '../../lib/live.svelte';
  import { router, streamHref } from '../../lib/router.svelte';
  import { analysisSources, partQuery } from '../../lib/transcode/inline';
  import Chart from '../../lib/components/Chart.svelte';
  import LogView from '../../lib/components/LogView.svelte';
  import PidTable from '../../lib/components/PidTable.svelte';
  import SubtitleTracks from '../../lib/components/SubtitleTracks.svelte';
  import Scte35Cues from '../../lib/components/Scte35Cues.svelte';
  import Tr101290Panel from '../../lib/components/Tr101290Panel.svelte';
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
  let partTr = $state.raw<Tr101290Report | null | undefined>(undefined);
  $effect(() => {
    const query = partQuery(part);
    if (query === '') {
      partAnalyzer = null;
      partTree = undefined;
      partTr = undefined;
      return;
    }
    let alive = true;
    let timer: number | undefined;
    const base = `/streams/${encodeURIComponent(st.id)}`;
    async function poll() {
      try {
        const [pids, psi, tr] = await Promise.all([
          api.get<{ analyzer: AnalyzerInfo }>(`${base}/pids${query}`),
          api.get<{ tree?: PsiDetail | null }>(`${base}/psi${query}`),
          api.get<{ report?: Tr101290Report | null }>(`${base}/tr101290${query}`),
        ]);
        if (!alive) return;
        partAnalyzer = pids.analyzer;
        partTree = psi.tree ?? null;
        partTr = tr.report ?? null;
      } catch {
        // The last numbers stay on screen; the next poll tries again.
      }
      if (alive) timer = window.setTimeout(() => void poll(), 2000);
    }
    partAnalyzer = null;
    partTree = undefined;
    partTr = undefined;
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
  /** The TR 101 290 report of the analyzer shown, and how to address it over REST. */
  const trReport = $derived(part?.part ? partTr : live.tr101290[st.id]?.[source === 'out' ? OUT_SIDE : source]);
  const trInput = $derived(part?.part || source === 'out' ? null : source);
  const trQuery = $derived(part?.part ? partQuery(part) : trInput === null ? '' : `?input=${encodeURIComponent(trInput)}`);

  type View = 'analysis' | 'log' | 'debug';
  const viewItems = $derived<{ key: View; label: string }[]>([
    { key: 'analysis', label: 'Streams' },
    { key: 'log', label: 'Log' },
    ...(hasDebug ? [{ key: 'debug' as const, label: 'Debug tools' }] : []),
  ]);
  const viewHref = (key: View) => (key === 'analysis' ? streamHref(st.id, 'analysis') : streamHref(st.id, 'analysis', key));

  /** The analyzers as buttons: what arrives (inputs) on one side, what leaves (the stream and its renditions) on the other. */
  const choices = $derived.by((): { key: string; label: string }[] => {
    if (!detail) return [];
    if (sources) return sources;
    return [
      { key: 'out', label: 'Outgoing stream' },
      ...detail.inputs.filter((i) => i.analyzer).map((i) => ({ key: i.id, label: `Input ${i.id}` })),
    ];
  });
  const isInput = (key: string) => key !== 'out' && !key.startsWith('part:');
  const inputChoices = $derived(choices.filter((c) => isInput(c.key)));
  const outputChoices = $derived(choices.filter((c) => !isInput(c.key)));

  const ms = (us: number) => `${(us / 1000).toFixed(1)} ms`;
</script>

<div class="an">
  <div class="bar">
    <nav class="seg views" aria-label="Analysis views">
      {#each viewItems as item (item.key)}
        <a href={viewHref(item.key)} class:active={view === item.key} aria-current={view === item.key ? 'page' : undefined}>{item.label}</a>
      {/each}
    </nav>
    {#if view === 'analysis' && detail}
      <div class="seg-row" role="group" aria-label="Analyzer source">
        {#if inputChoices.length > 0}
          <div class="side">
            <span class="t-label">Input</span>
            <div class="seg">
              {#each inputChoices as x (x.key)}
                <button type="button" aria-pressed={source === x.key} onclick={() => (source = x.key)}>{x.label}</button>
              {/each}
            </div>
          </div>
        {/if}
        <div class="side">
          <span class="t-label">Output</span>
          <div class="seg">
            {#each outputChoices as x (x.key)}
              <button type="button" aria-pressed={source === x.key} onclick={() => (source = x.key)}>{x.label}</button>
            {/each}
          </div>
        </div>
      </div>
    {/if}
  </div>

  {#if view === 'log'}
    <LogView stream={st.id} height="calc(100vh - 360px)" />
  {:else if view === 'debug'}
    <DebugTools {st} />
  {:else if !detail}
    <p class="t-meta">{st.failure ? 'Details are not available.' : 'Loading details.'}</p>
  {:else}
    {#if analyzer}
      <!-- The state is in the header; only a problem with the signal gets a line of its own here. -->
      {#if !analyzer.onair || analyzer.scrambled}
        <p class="sigline">
          {#if !analyzer.onair}<span class="bad">No signal</span>{/if}
          {#if analyzer.scrambled}<span class="warn">Scrambled</span>{/if}
        </p>
      {/if}
      <dl class="figs num">
        <div class="fs-kv"><dt>Bit rate</dt><dd>{bitrate(analyzer.bitrate_bps)}</dd></div>
        <div class="fs-kv"><dt>Packets</dt><dd>{int(analyzer.packets)}</dd></div>
        <div class="fs-kv"><dt>CC errors</dt><dd class:bad={analyzer.cc_errors > 0}>{int(analyzer.cc_errors)}</dd></div>
        <div class="fs-kv" title="PES start code and length errors"><dt>PES errors</dt><dd class:bad={analyzer.pes_start_errors + analyzer.pes_length_errors > 0}>{int(analyzer.pes_start_errors + analyzer.pes_length_errors)}</dd></div>
        <div class="fs-kv" title="PCR jumps without discontinuity indicator"><dt>PCR jumps</dt><dd class:bad={analyzer.pcr_discontinuities > 0}>{int(analyzer.pcr_discontinuities)}</dd></div>
        <div class="fs-kv" title="Largest PCR jitter of any PID in the last second, an estimate against arrival time"><dt>PCR jitter</dt><dd>{ms(analyzer.pcr_jitter_us)}</dd></div>
        <div class="fs-kv"><dt>Sync errors</dt><dd class:bad={analyzer.sync_errors > 0}>{int(analyzer.sync_errors)}</dd></div>
        <div class="fs-kv"><dt>TEI</dt><dd class:bad={analyzer.tei_errors > 0}>{int(analyzer.tei_errors)}</dd></div>
      </dl>

      <Tr101290Panel report={trReport} streamId={st.id} input={trInput} query={trQuery} />

      <section class="blk" aria-label="PIDs">
        <h3>PIDs <span class="n num">{int(analyzer.pids.length)}</span></h3>
        <p class="intro">Every PID in this stream with its bit rate and errors.</p>
        <PidTable pids={analyzer.pids} total={pidTotal} />
      </section>

      {#if (analyzer.subtitles ?? []).length > 0}
        <section class="blk" aria-label="Subtitles">
          <h3>Subtitles <span class="n num">{int((analyzer.subtitles ?? []).length)}</span></h3>
          <p class="intro">Subtitle tracks in this stream and what happens to them.</p>
          <SubtitleTracks tracks={analyzer.subtitles ?? []} />
        </section>
      {/if}
    {/if}

    {#if source === 'out'}<Scte35Cues streamId={st.id} events={st.events} />{/if}

    <div class="charts">
      <section class="blk">
        <h3>Bit rate</h3>
        <p class="intro">Outgoing stream and the input on air, last 10 minutes.</p>
        <Chart times={st.hist?.times ?? []} series={st.rateHistory} domain={st.histDomain} height={170} left={{ kind: 'rate' }} empty="Collecting samples while this page is open." label="Bit rate of the outgoing stream and the input on air, last 10 minutes" />
      </section>
      <section class="blk">
        <h3>Errors per second</h3>
        <p class="intro">Continuity, PES and PCR errors of the outgoing stream, last 10 minutes.</p>
        <Chart times={st.hist?.times ?? []} series={st.errorHistory} domain={st.histDomain} height={170} left={{ kind: 'count', minTop: 2 }} empty="Collecting samples while this page is open." label="CC errors, PES errors and PCR jumps of the outgoing stream per second, last 10 minutes" />
      </section>
    </div>
  {/if}
</div>

<style>
  .an {
    display: flex;
    flex-direction: column;
    gap: var(--s-6);
  }
  /* One toolbar row: the views as a segmented control, the analyzer source beside it. */
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3) var(--s-6);
  }
  .views a {
    display: inline-flex;
    align-items: center;
    padding: 3px 12px;
    min-height: 28px;
    border-radius: 4px;
    color: var(--ink-2);
    font-size: var(--t-body);
    font-weight: 500;
    text-decoration: none;
    white-space: nowrap;
    transition: background-color 120ms ease, color 120ms ease;
  }
  .views a.active {
    background: var(--paper);
    color: var(--navy);
    font-weight: 600;
    box-shadow:
      0 0 0 1px var(--line),
      0 1px 2px rgb(15 23 42 / 0.08);
  }
  @media (hover: hover) {
    .views a:hover:not(.active) {
      color: var(--ink);
    }
  }
  .seg-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-3) var(--s-6);
  }
  .side {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .side .seg {
    flex-wrap: wrap;
  }
  .sigline {
    display: flex;
    gap: var(--s-3);
    margin: 0 0 var(--s-3);
    font-weight: 600;
  }
  /* The figures sit on a grid of fixed columns: a value that grows never moves its neighbours. */
  .figs {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(120px, 1fr));
    gap: var(--s-4) var(--s-5);
    margin: 0;
    padding: var(--s-5) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .figs dd {
    font-size: var(--t-section);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
    min-height: 22px;
  }
  .bad {
    color: var(--alarm);
  }
  .warn {
    color: var(--warn);
  }
  .blk h3 {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
    margin: 0 0 var(--s-1);
    font-size: var(--t-section);
    font-weight: 600;
  }
  .blk h3 .n {
    font-size: var(--t-meta);
    font-weight: 400;
    color: var(--ink-3);
  }
  .intro {
    margin: 0 0 var(--s-3);
    color: var(--ink-2);
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--s-6);
  }
  @media (max-width: 1100px) {
    .charts {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
