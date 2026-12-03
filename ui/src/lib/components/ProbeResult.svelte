<script lang="ts">
  // The result of probing an input, readable first: whether it answers and why not, the facts of the
  // probe, what the input carries (per program, the PIDs in the row style of the analysis table) and,
  // closed, the raw response for a support request.
  import type { PidRow, ProbeResponse } from '../api-types';
  import { bitrate, bytes, int } from '../format';
  import { copyText } from '../clipboard';
  import Icon from './Icon.svelte';
  import PidTable from './PidTable.svelte';
  import StatusMark from './StatusMark.svelte';

  let { result, raw }: { result: ProbeResponse; raw: string } = $props();

  const analyzer = $derived(result.analyzer ?? null);
  /** Facts the figures below already say. */
  const SKIP = new Set(['First data', 'Received', 'Bit rate', 'Input type', 'Continuity errors', 'Scrambled']);
  const facts = $derived.by(() => {
    const out: { label: string; value: string }[] = [];
    out.push({ label: 'Time to first data', value: result.first_data_ms != null ? `${int(result.first_data_ms)} ms` : 'no data' });
    out.push({ label: 'Received', value: bytes(result.bytes) });
    if (analyzer) {
      out.push({ label: 'Bit rate', value: bitrate(analyzer.bitrate_bps) });
      out.push({ label: 'CC errors', value: int(analyzer.cc_errors) });
      out.push({ label: 'Scrambled', value: analyzer.scrambled ? 'yes' : 'no' });
    }
    for (const d of result.details ?? []) if (!SKIP.has(d.label)) out.push(d);
    return out;
  });

  /** The PIDs of each program of the PAT, and the rest (tables, null packets) last. */
  const groups = $derived.by(() => {
    const pids = analyzer?.pids ?? [];
    const byProgram = new Map<number, PidRow[]>();
    const other: PidRow[] = [];
    for (const p of pids) {
      if (p.program == null) {
        other.push(p);
        continue;
      }
      const list = byProgram.get(p.program) ?? [];
      list.push(p);
      byProgram.set(p.program, list);
    }
    const out = [...byProgram.entries()].sort((a, b) => a[0] - b[0]).map(([program, rows]) => ({ key: `p${program}`, title: `Program ${program}`, rows }));
    if (other.length > 0) out.push({ key: 'other', title: out.length > 0 ? 'Tables and other PIDs' : 'PIDs', rows: other });
    return out;
  });

  let copied = $state(false);
  let timer: number | undefined;
  async function copy() {
    if (await copyText(raw, 'Raw response copied.')) {
      copied = true;
      window.clearTimeout(timer);
      timer = window.setTimeout(() => (copied = false), 1600);
    }
  }
  $effect(() => () => window.clearTimeout(timer));
</script>

<div class="pr" role="status" aria-live="polite">
  <div class="state">
    <StatusMark status={result.ok ? 'onair' : 'error'} word={false} />
    <span class="head">{result.ok ? 'Input answers' : 'Input does not answer'}</span>
    <span class="why">{result.summary}</span>
  </div>

  <dl class="facts">
    {#each facts as f (f.label)}
      <div class="fs-kv"><dt class="k">{f.label}</dt><dd class="v num">{f.value}</dd></div>
    {/each}
  </dl>

  {#if groups.length > 0}
    <div class="carries">
      <h4>What it carries</h4>
      {#each groups as g, i (g.key)}
        <div class="group">
          <div class="gh"><span>{g.title}</span><span class="n num">{g.rows.length} {g.rows.length === 1 ? 'PID' : 'PIDs'}</span></div>
          <PidTable pids={g.rows} total={Math.max(analyzer?.bitrate_bps ?? 1, 1)} variant="probe" header={i === 0} />
        </div>
      {/each}
    </div>
  {/if}

  <details class="rawbox">
    <summary>Show raw response</summary>
    <div class="rawwrap">
      <button type="button" class="btn compact copy" onclick={copy} aria-label="Copy the raw response">
        <Icon name={copied ? 'check' : 'copy'} size={15} />
        {copied ? 'Copied' : 'Copy'}
      </button>
      <pre class="mono">{raw}</pre>
    </div>
  </details>
</div>

<style>
  .pr {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  .state {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
  }
  .state :global(svg),
  .state :global(.mark) {
    align-self: center;
  }
  .head {
    font-weight: 600;
  }
  .why {
    color: var(--ink-2);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: var(--s-4) var(--s-5);
    margin: 0;
    padding: var(--s-4) 0;
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .v {
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  h4 {
    margin: 0 0 var(--s-3);
    font-size: var(--t-body);
    font-weight: 600;
  }
  .group + .group {
    margin-top: var(--s-4);
  }
  .gh {
    display: flex;
    gap: var(--s-3);
    align-items: baseline;
    margin-bottom: var(--s-1);
    font-size: var(--t-meta);
    color: var(--ink-2);
    font-weight: 600;
  }
  .gh .n {
    color: var(--ink-3);
    font-weight: 400;
  }
  .rawbox summary {
    cursor: pointer;
    width: fit-content;
    color: var(--navy);
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .rawwrap {
    position: relative;
    margin-top: var(--s-3);
  }
  .copy {
    position: absolute;
    top: var(--s-2);
    right: calc(var(--s-2) + 12px);
    background: var(--paper);
  }
  pre {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
    max-height: 280px;
    overflow: auto;
    font-size: var(--t-meta);
    line-height: 1.6;
    white-space: pre;
  }
</style>
