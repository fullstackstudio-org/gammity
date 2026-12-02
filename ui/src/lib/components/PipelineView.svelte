<script lang="ts">
  // The pipeline of one stream: inputs stacked by priority, one block for the processing, outputs
  // stacked. Plain 1 px connectors carry the bit rate as text; the input on air is navy, a standby
  // input grey and dashed, a failed one red. Every node is a button that opens its tab with that
  // item. Under 720 px it is a vertical list without connectors.
  import type { StreamRow, StreamStatus } from '../api-types';
  import { bitrate, int } from '../format';
  import { processingLines, type CfgStream } from '../streamcfg';
  import { badgeText, isSlow, toneOf } from '../transcode/inline';
  import { speedText, STATE_META, type TranscoderState } from '../transcode/types';
  import { describeItem, inputState, outputState, typeWord } from '../streamkeys';
  import StatusMark from './StatusMark.svelte';

  let {
    row,
    detail,
    cfg,
    outputRates,
    onopen,
  }: {
    row: StreamRow;
    detail: StreamStatus;
    cfg: CfgStream | undefined;
    /** Output bit rates in bits per second, by output id. */
    outputRates: Record<string, number>;
    /** A node was clicked: the tab and, for an input or output, its id. */
    onopen: (tab: 'inputs' | 'outputs' | 'processing' | 'transcoding', id?: string) => void;
  } = $props();

  const MAX_OUTPUTS = 6;

  const byPriority = $derived(
    detail.inputs
      .map((input, index) => ({ input, index }))
      .sort((a, b) => a.input.priority - b.input.priority || a.index - b.index)
      .map((x) => x.input),
  );

  let allOutputs = $state(false);
  const outputs = $derived(allOutputs ? detail.outputs : detail.outputs.slice(0, MAX_OUTPUTS));
  const hidden = $derived(detail.outputs.length - outputs.length);

  const lines = $derived(processingLines(cfg));
  const tracks = $derived.by(() => {
    const streams = (detail.output_analyzer.psi?.programs ?? []).flatMap((p) => p.streams);
    const count = (kind: string) => streams.filter((s) => s.kind === kind).length;
    const parts: string[] = [];
    if (count('video') > 0) parts.push(`${count('video')} video`);
    if (count('audio') > 0) parts.push(`${count('audio')} audio`);
    const other = streams.length - count('video') - count('audio');
    if (other > 0) parts.push(`${other} other`);
    return parts.join(', ');
  });

  /** A stream that is transcoded shows the transcoder as a block of its own between processing and outputs. */
  const tc = $derived(detail.transcode ?? row.transcode ?? null);
  const tcState = $derived(tc ? (STATE_META[tc.state as TranscoderState]?.label ?? tc.state) : '');

  const cfgItem = (kind: 'inputs' | 'outputs', id: string) => (cfg?.[kind] as { id: string; type: string }[] | undefined)?.find((x) => x.id === id);
</script>

<div class="pipe" aria-label="Pipeline of {row.name}">
  <h3 class="t-label h-in">Inputs</h3>
  <h3 class="t-label h-mid">Processing</h3>
  <h3 class="t-label h-out">Outputs</h3>

  <section class="nodes in" aria-label="Inputs">
    {#each byPriority as input (input.id)}
      {@const st = inputState(input)}
      {@const c = cfgItem('inputs', input.id)}
      <div class="lane">
        <button type="button" class="node" class:active={input.active} class:off={!input.enabled} onclick={() => onopen('inputs', input.id)} aria-label="Input {input.id}: {st.word}">
          <StatusMark status={st.mark} word={false} />
          <span class="txt">
            <span class="l1"><b>{typeWord(input.kind)}</b> <span class="mono addr" title={input.target ?? ''}>{c ? describeItem(c) : (input.target ?? input.id)}</span></span>
            <span class="l2">{st.word}{#if byPriority.length > 1}<span> · priority {input.priority}</span>{/if}</span>
          </span>
        </button>
        <span class="stub right {st.line}" aria-hidden="true">
          {#if input.active && input.analyzer}<span class="rate num">{bitrate(input.analyzer.bitrate_bps)}</span>{/if}
        </span>
      </div>
    {:else}
      <p class="none t-meta">This stream has no inputs.</p>
    {/each}
  </section>

  <section class="mid" aria-label="Processing">
    <button type="button" class="node block" onclick={() => onopen('processing')} aria-label="Processing: open the Processing tab">
      <span class="txt">
        {#each lines as l, i (l)}<span class={i === 0 ? 'l1' : 'l2'}>{l}</span>{/each}
        {#if tracks}<span class="l2">{tracks}</span>{/if}
      </span>
    </button>
    {#if tc}
      <button type="button" class="node block tc" data-tone={toneOf(tc.state)} onclick={() => onopen('transcoding')} aria-label="Transcoding: {badgeText(tc)}, {tcState}. Open the Transcoding tab">
        <span class="txt">
          <span class="l1"><b>{badgeText(tc)}</b></span>
          <span class="l2">
            {tcState}{#if tc.hw && tc.hw !== 'none'} · {tc.hw}{:else if tc.state === 'running'} · software{/if}{#if tc.speed != null}
              · <span class:slow={isSlow(tc.state, tc.speed)}>{speedText(tc.speed)}</span>{/if}
          </span>
          {#if tc.error}<span class="l2 err">{tc.error}</span>{/if}
        </span>
      </button>
    {/if}
  </section>

  <section class="nodes outs" aria-label="Outputs">
    {#each outputs as o (o.id)}
      {@const st = outputState(o)}
      {@const c = cfgItem('outputs', o.id)}
      <div class="lane">
        <span class="stub left {st.mark === 'error' ? 'failed' : st.mark === 'onair' ? 'live' : 'standby'}" aria-hidden="true">
          {#if st.mark === 'onair' && outputRates[o.id] !== undefined}<span class="rate num">{bitrate(outputRates[o.id])}</span>{/if}
        </span>
        <button type="button" class="node" class:off={st.mark === 'off'} onclick={() => onopen('outputs', o.id)} aria-label="Output {o.id}: {st.word}">
          <StatusMark status={st.mark} word={false} />
          <span class="txt">
            <span class="l1"><b>{typeWord(c?.type)}</b> <span class="mono addr" title={o.target ?? ''}>{c ? describeItem(c) : (o.target ?? o.id)}</span></span>
            <span class="l2">{st.word} · {int(o.sessions)} {o.sessions === 1 ? 'viewer' : 'viewers'}</span>
          </span>
        </button>
      </div>
    {:else}
      <p class="none t-meta">This stream has no outputs.</p>
    {/each}
    {#if hidden > 0}
      <button type="button" class="more t-meta" onclick={() => (allOutputs = true)}>+{hidden} more</button>
    {:else if allOutputs && detail.outputs.length > MAX_OUTPUTS}
      <button type="button" class="more t-meta" onclick={() => (allOutputs = false)}>Show fewer</button>
    {/if}
  </section>
</div>

<style>
  .pipe {
    --gap: 64px;
    display: grid;
    grid-template-columns: minmax(0, 1fr) var(--gap) minmax(0, 0.8fr) var(--gap) minmax(0, 1fr);
    grid-template-areas:
      'hin . hmid . hout'
      'in . mid . outs';
    row-gap: var(--s-2);
    align-items: center;
  }
  h3 {
    margin: 0;
  }
  .h-in {
    grid-area: hin;
  }
  .h-mid {
    grid-area: hmid;
  }
  .h-out {
    grid-area: hout;
  }
  .in {
    grid-area: in;
  }
  .mid {
    grid-area: mid;
  }
  .outs {
    grid-area: outs;
  }
  .nodes {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  /* The spine that joins the stubs of the inputs (or of the outputs) to the processing block. */
  .nodes::after {
    content: '';
    position: absolute;
    top: 28px;
    bottom: 28px;
    width: 1px;
    background: var(--line-strong);
  }
  .nodes.in::after {
    right: calc(var(--gap) * -1);
  }
  .nodes.outs::after {
    left: calc(var(--gap) * -1);
  }
  .mid {
    position: relative;
    min-width: 0;
  }
  .mid::before,
  .mid::after {
    content: '';
    position: absolute;
    top: 50%;
    width: var(--gap);
    border-top: 1px solid var(--line-strong);
  }
  .mid::before {
    right: 100%;
  }
  .mid::after {
    left: 100%;
  }
  .lane {
    display: flex;
    align-items: center;
    min-width: 0;
  }
  .lane > .node {
    flex: 1;
  }
  .node {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-height: 56px;
    min-width: 0;
    padding: 6px var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-control);
    background: var(--paper);
    cursor: pointer;
    transition: border-color 120ms ease, background-color 120ms ease;
  }
  .mid {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .mid .node {
    width: 100%;
  }
  .node.tc[data-tone='bad'] {
    border-color: color-mix(in srgb, var(--alarm) 45%, var(--line));
  }
  .node.tc[data-tone='warn'] {
    border-color: color-mix(in srgb, var(--warn) 45%, var(--line));
  }
  .slow {
    color: var(--caution);
    font-weight: 600;
  }
  .err {
    color: var(--alarm);
  }
  .node:hover {
    border-color: var(--line-strong);
    background: var(--sunk);
  }
  .node:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 1px;
  }
  .node.active {
    border-color: var(--navy-edge);
    background: var(--navy-tint);
  }
  .node.off {
    color: var(--ink-3);
  }
  .txt {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 1px;
  }
  .l1 {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--t-body);
  }
  .l2 {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .addr {
    font-size: 12.5px;
  }
  .block {
    align-items: flex-start;
  }
  .block .txt {
    gap: 2px;
  }
  .stub {
    position: relative;
    flex: 0 0 var(--gap);
    height: 0;
    border-top: 1px solid var(--line-strong);
  }
  .stub.right {
    margin-right: calc(var(--gap) * -1);
  }
  .stub.left {
    margin-left: calc(var(--gap) * -1);
  }
  .stub.live {
    border-top: 2px solid var(--navy);
  }
  .stub.standby {
    border-top: 1px dashed var(--off);
  }
  .stub.failed {
    border-top: 2px solid var(--alarm);
  }
  .rate {
    position: absolute;
    bottom: 4px;
    right: 4px;
    font-size: 11px;
    color: var(--ink-2);
    white-space: nowrap;
  }
  .stub.left .rate {
    right: auto;
    left: 4px;
  }
  .none {
    margin: 0;
    padding: var(--s-3);
  }
  .more {
    all: unset;
    cursor: pointer;
    color: var(--navy);
    padding: var(--s-1) var(--s-2);
  }
  .more:focus-visible {
    outline: 2px solid var(--navy);
  }
  @media (max-width: 720px) {
    .pipe {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas: 'hin' 'in' 'hmid' 'mid' 'hout' 'outs';
    }
    .nodes {
      margin-bottom: var(--s-3);
    }
    .nodes::after,
    .mid::before,
    .mid::after,
    .stub {
      display: none;
    }
    .mid {
      margin-bottom: var(--s-3);
    }
  }
</style>
