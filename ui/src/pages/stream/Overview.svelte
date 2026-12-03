<script lang="ts">
  // Overview of one stream, laid out like the stream page of Flussonic and showing only live
  // things: the big live player on the left with the events below it, and on the right the state in
  // a line, the Input and Output media info and the traffic and viewers of the last minutes. Every
  // setting of the stream is edited on the other tabs (the name, guide and start mode on Settings).

  import { auth } from '../../lib/auth.svelte';
  import { bitrate, clockShort, duration, int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { dataPids, firstVideo, qualityClass } from '../../lib/mediainfo';
  import AdBreakControl from '../../lib/components/AdBreakControl.svelte';
  import Chart, { type ChartSeries } from '../../lib/components/Chart.svelte';
  import MediaInfo from '../../lib/components/MediaInfo.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { BAD_EVENTS, EVENT_TEXT, type StreamState } from './state.svelte';

  let { st }: { st: StreamState } = $props();
  const s = $derived(st.s);
  const row = $derived(st.row);
  const detail = $derived(st.detail);

  const recent = $derived(st.events.slice(0, 20));

  // The tracks in and out: read now and every few seconds while this page is visible.
  $effect(() => st.media.start());

  // The data PIDs beside the tracks (SCTE-35, EIT), from the analyzer of each side.
  const outputData = $derived(dataPids(detail?.output_analyzer.pids ?? []));
  const inputData = $derived(dataPids(detail?.inputs.find((i) => i.active)?.analyzer?.pids ?? []));

  // The player itself lives in the stream page shell (so it keeps playing on the other tabs); this
  // is the place it is put in.
  let playerSlot = $state<HTMLDivElement>();
  $effect(() => {
    const el = playerSlot;
    if (!el) return;
    st.playerSlot = el;
    return () => {
      if (st.playerSlot === el) st.playerSlot = null;
    };
  });

  // The state line of the right column.
  const tints = { onair: 'var(--onair-tint)', error: 'var(--alarm-tint)', starting: 'var(--wait-tint)', idle: 'var(--wait-tint)', no_input: 'var(--off-tint)', off: 'var(--off-tint)' } as const;
  const STATE_WORD = { onair: 'On air', error: 'Off air', starting: 'Waiting for signal', idle: 'Idle', no_input: 'No input', off: 'Turned off' } as const;
  const picture = $derived.by(() => {
    const v = firstVideo(st.media.data?.output.tracks ?? []);
    const cls = qualityClass(v?.width, v?.height);
    return cls && v ? { cls, size: v.width && v.height ? `${v.width}x${v.height}` : '' } : null;
  });
  const uptime = $derived(row?.status === 'onair' && row.online_since_ms ? duration((live.now - row.online_since_ms) / 1000) : null);

  // Traffic in and out and the viewers, last minutes.
  const traffic = $derived<ChartSeries[]>([
    ...st.rateHistory,
    { key: 'viewers', label: 'Viewers', color: 'var(--kind-viewers)', values: st.hist?.viewers ?? [], axis: 'r', dash: '1 3', format: (v) => int(v) },
  ]);

  let trafficWidth = $state(600);


</script>

{#if auth.canOperate && st.cfg?.processing?.scte35?.insert}
  <AdBreakControl streamId={st.id} events={st.events} />
{/if}

{#if detail && detail.warnings.length > 0}
  <div class="notice" role="note">
    <strong>Check the config:</strong>
    <ul>
      {#each detail.warnings as w (w)}<li>{w}</li>{/each}
    </ul>
  </div>
{/if}

{#if detail && row}
  <div class="stage">
    <div class="left">
      <div class="playerslot" bind:this={playerSlot}></div>

      <section class="events-block" aria-label="Events">
        <h2 class="t-section">Events</h2>
        {#if recent.length > 0}
          <ol class="events">
            {#each recent as e (`${e.at_ms}-${e.kind}-${e.input ?? ''}-${e.scte35?.seq ?? ''}`)}
              <li>
                <span class="num t-meta">{clockShort(e.at_ms)}</span>
                <span class="kind" class:bad={BAD_EVENTS.has(e.kind)} class:ok={e.kind === 'input_up' || e.kind === 'softcam_recovered'}>{EVENT_TEXT[e.kind] ?? e.kind}</span>
                <span class="why-text">
                  {#if e.kind === 'input_switch' || e.kind === 'manual'}{e.from ? `${e.from} to ${e.input ?? '-'}` : (e.input ?? '')}: {:else if e.input}{e.input}: {/if}{e.reason}
                </span>
              </li>
            {/each}
          </ol>
        {:else if detail.backup.last_switch}
          <p class="t-meta">No events since this page opened. Last switch to {detail.backup.last_switch.to}: {detail.backup.last_switch.reason}.</p>
        {:else}
          <p class="t-meta">No events since this page opened. Input switches and restarts show up here as they happen.</p>
        {/if}
      </section>
    </div>

    <div class="right">
      <div class="state">
        <span class="pill" style:background={tints[row.status]}>
          <StatusMark status={row.status} word={false} />
          <span>{STATE_WORD[row.status]}</span>
        </span>
        <span class="facts num">
          {#if picture}<span class="cls" title="The picture the stream sends">{picture.cls}{#if picture.size}<span class="size">{picture.size}</span>{/if}</span>{/if}
          <span title="Bit rate of the stream that is sent">{row.status === 'off' ? '-' : bitrate(row.bitrate_bps)}</span>
          {#if uptime}<span title="On air without a break for">up {uptime}</span>{/if}
          <span>{int(row.sessions)} {row.sessions === 1 ? 'viewer' : 'viewers'}</span>
        </span>
      </div>

      <section class="media" aria-label="Media info">
        <MediaInfo stream={st.id} media={st.media.data} failure={st.media.failure} {inputData} {outputData} inputPids={detail?.inputs.find((i) => i.active)?.analyzer?.pids ?? []} outputPids={detail?.output_analyzer.pids ?? []} playUrls={st.urls} />
      </section>

      <section class="traffic" aria-label="Traffic" bind:clientWidth={trafficWidth}>
        <h2 class="t-section">Traffic, last 10 minutes</h2>
        <Chart
          times={st.hist?.times ?? []}
          series={traffic}
          domain={st.histDomain}
          height={190}
          xStep={trafficWidth < 480 ? 3 * 60_000 : undefined}
          left={{ kind: 'rate' }}
          right={{ kind: 'count', minTop: 4 }}
          empty="Collecting samples while this page is open."
          label="Bit rate of the outgoing stream and the input on air, and the viewers, last 10 minutes"
        />
      </section>
    </div>
  </div>
{:else if !st.failure}
  <p class="t-meta" aria-busy="true">Loading the stream.</p>
{/if}

<style>
  .stage {
    display: grid;
    grid-template-columns: minmax(0, 57fr) minmax(0, 43fr);
    gap: var(--s-6);
    align-items: start;
  }
  .left,
  .right {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
  .playerslot {
    aspect-ratio: 16 / 9;
    border-radius: var(--r-panel);
    background: var(--video);
  }
  .state {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    min-height: 36px;
  }
  .pill {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    padding: 4px 12px 4px 10px;
    border-radius: var(--r-pill);
    font-weight: 500;
  }
  .facts {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-4);
    color: var(--ink-2);
  }
  .cls {
    color: var(--ink);
    font-weight: 600;
  }
  .size {
    margin-left: 6px;
    font-weight: 400;
    color: var(--ink-2);
  }
  .media {
    padding: var(--s-4) var(--s-5) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
  }
  .traffic {
    padding: var(--s-4) var(--s-5) var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    --kind-viewers: #1b7564;
  }
  h2 {
    margin: 0 0 var(--s-3);
  }
  .events {
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 260px;
    overflow-y: auto;
  }
  .events li {
    display: grid;
    grid-template-columns: 4.5rem 9.5rem minmax(0, 1fr);
    gap: var(--s-3);
    align-items: baseline;
    padding: 6px 0;
    border-bottom: 1px solid var(--line);
  }
  .events li:last-child {
    border-bottom: 0;
  }
  .kind {
    font-weight: 500;
  }
  .kind.bad {
    color: var(--alarm);
  }
  .kind.ok {
    color: var(--onair);
  }
  .why-text {
    color: var(--ink-2);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .notice {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    border: 1px solid color-mix(in srgb, var(--warn) 45%, var(--line));
    border-radius: var(--r-control);
    background: var(--warn-tint);
  }
  .notice ul {
    margin: 4px 0 0 18px;
    padding: 0;
  }
  @media (max-width: 1100px) {
    .stage {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 760px) {
    .events li {
      grid-template-columns: 4.5rem minmax(0, 1fr);
    }
    .events .why-text {
      grid-column: 1 / -1;
    }
    .media,
    .traffic {
      padding: var(--s-3) var(--s-4);
    }
  }
</style>
