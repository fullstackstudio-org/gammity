<script lang="ts">
  // The signal chain of one stream: inputs stacked by priority (the active one highlighted),
  // then the processing, then the outputs, with the live bit rate on the connectors. This is how
  // an engineer thinks about a headend channel.
  import type { InputInfo, OutputInfo, StreamRow, StreamStatus } from '../api-types';
  import { bitrate, int } from '../format';
  import { kindLabel, processingLines, type CfgStream } from '../streamcfg';
  import Sparkline from './Sparkline.svelte';

  let {
    row,
    detail,
    cfg,
    outputRates,
    spark,
  }: {
    row: StreamRow;
    detail: StreamStatus;
    cfg: CfgStream | undefined;
    /** Output bit rates in bits per second, by output id. */
    outputRates: Record<string, number>;
    spark: number[];
  } = $props();

  const reasonText: Record<string, string> = {
    no_data: 'no data',
    no_psi: 'no PAT/PMT',
    scrambled: 'scrambled',
    cc_errors: 'CC errors',
  };

  function inputState(i: InputInfo): { word: string; shape: 'dot' | 'ring' | 'square' | 'dash'; color: string } {
    if (!i.enabled) return { word: 'Off', shape: 'dash', color: 'var(--muted)' };
    if (i.error) return { word: 'Error', shape: 'square', color: 'var(--alarm)' };
    const why = i.health_reason ? `, ${reasonText[i.health_reason] ?? i.health_reason}` : '';
    if (i.active && i.signal) return { word: 'On air', shape: 'dot', color: 'var(--onair)' };
    if (i.active) return { word: `On air, no signal${why}`, shape: 'square', color: 'var(--alarm)' };
    if (i.health === 'healthy') return { word: 'Standby, healthy', shape: 'ring', color: 'var(--onair)' };
    if (i.health === 'starting') return { word: 'Starting', shape: 'ring', color: 'var(--caution)' };
    if (i.health === 'unhealthy') return { word: `Unavailable${why}`, shape: 'square', color: 'var(--alarm)' };
    return { word: 'Standby, not running', shape: 'dash', color: 'var(--muted)' };
  }

  /** Inputs by priority (1 first), ties in config order. */
  const byPriority = $derived(
    detail.inputs
      .map((input, index) => ({ input, index }))
      .sort((a, b) => a.input.priority - b.input.priority || a.index - b.index)
      .map((x) => x.input),
  );

  function outputState(o: OutputInfo): { word: string; shape: 'dot' | 'ring' | 'square' | 'dash'; color: string } {
    switch (o.state) {
      case 'running':
        return { word: 'Online', shape: 'dot', color: 'var(--onair)' };
      case 'failed':
        return { word: 'Error', shape: 'square', color: 'var(--alarm)' };
      case 'starting':
        return { word: 'Waiting', shape: 'ring', color: 'var(--caution)' };
      case 'disabled':
        return { word: 'Off', shape: 'dash', color: 'var(--muted)' };
      case 'stopped':
        return { word: 'Stopped', shape: 'dash', color: 'var(--muted)' };
      case 'unavailable':
        return { word: 'Not available', shape: 'ring', color: 'var(--caution)' };
      case 'unsupported_codec':
        return { word: 'Unsupported codec', shape: 'square', color: 'var(--caution)' };
      default:
        return { word: 'Idle, no viewers', shape: 'dash', color: 'var(--muted)' };
    }
  }

  const lines = $derived(processingLines(cfg));
  const tracks = $derived.by(() => {
    const programs = detail.output_analyzer.psi?.programs ?? [];
    const streams = programs.flatMap((p) => p.streams);
    const count = (kind: string) => streams.filter((s) => s.kind === kind).length;
    const parts: string[] = [];
    if (count('video') > 0) parts.push(`${count('video')} video`);
    if (count('audio') > 0) parts.push(`${count('audio')} audio`);
    const other = streams.length - count('video') - count('audio');
    if (other > 0) parts.push(`${other} other`);
    return parts.join(', ');
  });
</script>

{#snippet mark(shape: 'dot' | 'ring' | 'square' | 'dash', color: string)}
  <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true" class="shrink-0">
    {#if shape === 'dot'}
      <circle cx="5" cy="5" r="4.5" fill={color} />
    {:else if shape === 'ring'}
      <circle cx="5" cy="5" r="3.6" fill="none" stroke={color} stroke-width="1.8" />
    {:else if shape === 'square'}
      <rect x="0.75" y="0.75" width="8.5" height="8.5" fill={color} />
    {:else}
      <rect x="0.5" y="4" width="9" height="2" rx="1" fill={color} />
    {/if}
  </svg>
{/snippet}

<div class="chain" aria-label="Signal chain of {row.name}">
  <div class="col">
    <div class="col-title">Inputs</div>
    {#if detail.backup.last_switch}
      <div class="t-small switch-note" title={detail.backup.last_switch.reason}>
        Switched to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason}{#if !detail.backup.automatic}, manual selection{/if}
      </div>
    {/if}
    {#each byPriority as input (input.id)}
      {@const st = inputState(input)}
      {@const target = input.target}
      <div class="lane">
        <div class="card" class:active={input.active} class:dim={!input.enabled}>
          <div class="top">
            <span class="tag kind">{input.kind}</span>
            <span class="idname">{input.id}</span>
            <span class="prio t-small">Priority {input.priority}</span>
          </div>
          {#if target}<div class="addr mono" title={target}>{target}</div>{/if}
          <div class="state" style:color={st.color}>
            {@render mark(st.shape, st.color)}
            <span>{st.word}</span>
          </div>
          {#if input.error}<div class="err" title={input.error}>{input.error}</div>{/if}
          <div class="nums num t-small">
            {input.analyzer ? bitrate(input.analyzer.bitrate_bps) : '-'}
            {#if (input.analyzer?.cc_errors ?? 0) > 0}
              <span class="bad">{int(input.analyzer?.cc_errors ?? 0)} CC errors</span>
            {/if}
          </div>
        </div>
        <div class="wire" class:live={input.active} class:dead={input.active && !input.signal}>
          {#if input.active && input.analyzer}<span class="rate num">{bitrate(input.analyzer.bitrate_bps)}</span>{/if}
          <span class="line"></span>
        </div>
      </div>
    {:else}
      <div class="card dim"><span class="t-small">This stream has no inputs.</span></div>
    {/each}
  </div>

  <div class="col mid">
    <div class="col-title">Processing</div>
    <div class="card proc">
      <div class="proc-title">Outgoing stream</div>
      <div class="rate-big num">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}</div>
      {#if row.video_codec || tracks}
        <div class="t-small">{[row.video_codec, tracks].filter(Boolean).join(', ')}</div>
      {/if}
      <Sparkline values={spark} width={170} height={34} color={row.status === 'error' ? 'var(--alarm)' : 'var(--accent)'} />
      <ul class="plines">
        {#each lines as line (line)}<li>{line}</li>{/each}
      </ul>
      {#if row.cc_errors_1m > 0}
        <div class="bad num">{int(row.cc_errors_1m)} CC errors in the last minute</div>
      {/if}
    </div>
  </div>

  <div class="col">
    <div class="col-title">Outputs</div>
    {#each detail.outputs as o (o.id)}
      {@const st = outputState(o)}
      <div class="lane out">
        <div class="wire" class:live={o.state === 'running'}>
          {#if o.state === 'running' && outputRates[o.id] !== undefined}
            <span class="rate num">{bitrate(outputRates[o.id])}</span>
          {/if}
          <span class="line"></span>
        </div>
        <div class="card" class:dim={o.state === 'disabled'}>
          <div class="top">
            <span class="tag kind">{kindLabel(o.kind)}</span>
            <span class="idname">{o.id}</span>
            <span class="prio t-small num">{int(o.sessions)} {o.sessions === 1 ? 'viewer' : 'viewers'}</span>
          </div>
          {#if o.target}<div class="addr mono" title={o.target}>{o.target}</div>{/if}
          <div class="state" style:color={st.color}>
            {@render mark(st.shape, st.color)}
            <span>{st.word}</span>
          </div>
          {#if o.reason}<div class="err" title={o.reason}>{o.reason}</div>{/if}
          {#if o.dropped_chunks > 0}<div class="nums bad num">{int(o.dropped_chunks)} missed by a slow client</div>{/if}
        </div>
      </div>
    {:else}
      <div class="card dim"><span class="t-small">This stream has no outputs.</span></div>
    {/each}
  </div>
</div>

<style>
  .chain {
    display: grid;
    grid-template-columns: minmax(0, 1.2fr) minmax(200px, 0.75fr) minmax(0, 1.2fr);
    align-items: stretch;
  }
  .col {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .col-title {
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .switch-note {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .lane {
    display: flex;
    flex: 1 1 auto;
    align-items: stretch;
    min-width: 0;
  }
  .card {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 10px 12px;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .card.active {
    border-color: var(--accent);
    box-shadow: inset 3px 0 0 var(--accent);
    background: color-mix(in srgb, var(--accent) 6%, var(--surface));
  }
  .card.dim {
    opacity: 0.65;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .idname {
    font-weight: 600;
    font-size: 14.5px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .prio {
    margin-left: auto;
    white-space: nowrap;
  }
  .addr {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--muted);
  }
  .state {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 13.5px;
    font-weight: 600;
  }
  .err {
    color: var(--alarm);
    font-size: 13px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .nums {
    display: flex;
    gap: 12px;
  }
  .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .wire {
    position: relative;
    flex: 0 0 76px;
    display: flex;
    flex-direction: column;
    justify-content: center;
    align-items: stretch;
    color: var(--line);
  }
  .wire .line {
    display: block;
    height: 0;
    border-top: 2px dashed currentColor;
    position: relative;
  }
  .wire.live {
    color: var(--accent);
  }
  .wire.live .line {
    border-top-style: solid;
  }
  .wire.dead {
    color: var(--alarm);
  }
  .wire .line::after {
    content: '';
    position: absolute;
    right: -1px;
    top: -6px;
    border-left: 7px solid currentColor;
    border-top: 5px solid transparent;
    border-bottom: 5px solid transparent;
  }
  .rate {
    position: absolute;
    left: 0;
    right: 0;
    top: calc(50% - 22px);
    text-align: center;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--accent);
    white-space: nowrap;
  }
  .mid .proc {
    flex: 1;
    align-items: flex-start;
    justify-content: center;
    gap: 6px;
    padding: 14px 16px;
    border-width: 2px;
    border-color: var(--line);
    background: var(--surface-2);
  }
  .proc-title {
    font-size: 13px;
    color: var(--muted);
    font-weight: 500;
  }
  .rate-big {
    font-size: 26px;
    font-weight: 600;
    line-height: 1.1;
  }
  .plines {
    margin: 4px 0 0;
    padding: 0;
    list-style: none;
    font-size: 13.5px;
    line-height: 1.55;
  }
  @media (max-width: 1100px) {
    .chain {
      grid-template-columns: minmax(0, 1fr);
      gap: 16px;
    }
    .wire {
      flex-basis: 40px;
    }
  }
</style>
