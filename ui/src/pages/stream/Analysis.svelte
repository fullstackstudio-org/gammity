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
  import Scte35Cues from '../../lib/components/Scte35Cues.svelte';
  import Tabs from '../../lib/components/Tabs.svelte';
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
  <div class="views">
    <Tabs items={viewItems} current={view} href={viewHref} label="Analysis views" />
  </div>

  {#if view === 'log'}
    <LogView stream={st.id} height="calc(100vh - 360px)" flat />
  {:else if view === 'debug'}
    <DebugTools {st} />
  {:else if !detail}
    <p class="t-meta">{st.failure ? 'Details are not available.' : 'Loading details.'}</p>
  {:else}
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

      <section class="blk" aria-label="PIDs">
        <h3>PIDs <span class="n num">{int(analyzer.pids.length)}</span></h3>
        <PidTable pids={analyzer.pids} total={pidTotal} />
      </section>

      {#if (analyzer.subtitles ?? []).length > 0}
        <section class="blk" aria-label="Subtitle tracks">
          <h3>Subtitles</h3>
          <ul class="subs">
            {#each analyzer.subtitles ?? [] as sub (`${sub.kind}-${sub.pid}-${sub.page ?? ''}-${sub.channel ?? ''}`)}
              <li title={sub.convertible ? 'HLS and DASH outputs can offer this track as text' : 'Passed through in TS outputs; not converted to text'}>
                <strong>{subtitleName(sub)}</strong>
                {#if sub.language}<span class="num">{sub.language}</span>{/if}
                {#if sub.hearing_impaired}<span>hard of hearing</span>{/if}
                <span class="num muted">PID {sub.pid}</span>
                <span class:muted={!sub.convertible}>{sub.convertible ? (sub.kind === 'dvb_subtitle' ? 'text (OCR)' : 'text') : 'passthrough'}</span>
                {#if sub.kind === 'dvb_subtitle' && sub.ocr}
                  {@const ocr = sub.ocr}
                  <span class:ok={ocr.status === 'active'} class:muted={ocr.status === 'off'} class:warn={ocr.status.startsWith('unavailable')} title={`OCR ${ocr.status}`}>
                    {ocr.status === 'active' ? 'OCR active' : ocr.status === 'off' ? 'OCR off' : 'OCR unavailable'}
                  </span>
                  {#if ocr.status === 'active'}
                    {#if ocr.last_text}<span class="ocrtext" title={ocr.last_text}>{ocr.last_text}</span>{/if}
                    <span class="num muted" title="Average and last recognition time">avg {ocr.average_us != null ? (ocr.average_us / 1000).toFixed(1) : '-'} ms, last {ocr.last_us != null ? (ocr.last_us / 1000).toFixed(1) : '-'} ms</span>
                    <span class="num muted" title="Recognised, reused (cache or repeat), skipped (workers busy)">{int(ocr.events)} recognised, {int(ocr.reused)} reused, {int(ocr.skipped)} skipped</span>
                  {/if}
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    {/if}

    {#if source === 'out'}<Scte35Cues streamId={st.id} events={st.events} />{/if}

    <div class="charts">
      <section class="blk">
        <h3>Bit rate, last 10 minutes</h3>
        <Chart times={st.hist?.times ?? []} series={st.rateHistory} domain={st.histDomain} height={170} left={{ kind: 'rate' }} empty="Collecting samples while this page is open." label="Bit rate of the outgoing stream and the input on air, last 10 minutes" />
      </section>
      <section class="blk">
        <h3>Errors per second, last 10 minutes</h3>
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
  /* The views of the tab: the same underline as the tabs of the page, on a hairline. */
  .views {
    border-bottom: 1px solid var(--line);
    margin-bottom: calc(var(--s-2) * -1);
  }
  .views :global(a) {
    padding-left: var(--s-4);
    padding-right: var(--s-4);
  }
  .views :global(a:first-child) {
    padding-left: 0;
  }
  .views :global(a.active::after) {
    left: var(--s-4);
    right: var(--s-4);
  }
  .views :global(a.active:first-child::after) {
    left: 0;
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
  .ok {
    color: var(--onair);
  }
  .warn {
    color: var(--warn);
  }
  .muted {
    color: var(--ink-3);
  }
  .blk h3 {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
    margin: 0 0 var(--s-3);
    font-size: var(--t-section);
    font-weight: 600;
  }
  .blk h3 .n {
    font-size: var(--t-meta);
    font-weight: 400;
    color: var(--ink-3);
  }
  .subs {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .subs li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px var(--s-4);
    padding: 10px 0;
    border-bottom: 1px solid var(--line);
    min-width: 0;
  }
  .subs li:last-child {
    border-bottom: 0;
  }
  .ocrtext {
    max-width: 32ch;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-style: italic;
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
