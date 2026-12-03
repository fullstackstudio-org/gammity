<script lang="ts">
  // The ad markers (SCTE-35) of the outgoing stream (Analysis tab), newest first: a calm list of
  // hairline rows with fixed columns. The running break is marked with an amber word and a countdown.
  import type { Scte35CueInfo } from '../api-types';
  import type { StreamEventInfo } from '../api-types';
  import { dateTime, int } from '../format';
  import { Scte35State, clockSpan, runningBreak, seconds, sourceWord } from '../scte35.svelte';

  let { streamId, events }: { streamId: string; events: StreamEventInfo[] } = $props();

  // svelte-ignore state_referenced_locally
  const st = new Scte35State(streamId);
  $effect(() => st.start());
  $effect(() => st.follow(events));

  // A clock for the relative times and the countdown.
  let now = $state(Date.now());
  $effect(() => {
    const t = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(t);
  });

  const cues = $derived(st.data?.cues ?? []);
  const counts = $derived(Object.entries(st.data?.counts ?? {}));
  const running = $derived(runningBreak(cues, now));

  /** "Break start", "Break end", "Cancelled" or the command in words. */
  function typeName(c: Scte35CueInfo): string {
    if (c.cancel) return 'Cancelled';
    if (c.kind === 'out') return 'Break start';
    if (c.kind === 'in') return 'Break end';
    const words = c.command.replace(/_/g, ' ');
    return words.charAt(0).toUpperCase() + words.slice(1);
  }

  function ago(ms: number): string {
    const s = Math.max(0, Math.floor((now - ms) / 1000));
    if (s < 5) return 'just now';
    if (s < 60) return `${s} s ago`;
    if (s < 3600) return `${Math.floor(s / 60)} min ago`;
    if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
    return `${Math.floor(s / 86400)} d ago`;
  }

  /** Is this the cue that opened the break running now? */
  const isRunning = (c: Scte35CueInfo) => running != null && c.kind === 'out' && !c.cancel && c.at_ms === running.startMs;
</script>

<section class="blk" aria-label="Ad markers (SCTE-35)">
  <h3>Ad markers (SCTE-35)
    {#if cues.length > 0}<span class="n num">{int(cues.length)}</span>{/if}
  </h3>
  <p class="intro">Ad breaks announced in the outgoing stream, newest first.
    {#if counts.length > 0}<span class="num muted">{#each counts as [command, n], i (command)}{i > 0 ? ', ' : ''}{command.replace(/_/g, ' ')} {int(n)}{/each}</span>{/if}
  </p>
  {#if st.failure}
    <p class="bad">Could not load the ad markers: {st.failure}</p>
  {:else if cues.length === 0}
    <p class="muted">No ad markers in the outgoing stream yet.</p>
  {:else}
    <div class="scroll">
      <table class="cues">
        <colgroup>
          <col class="c-time" />
          <col class="c-type" />
          <col class="c-src" />
          <col class="c-dur" />
          <col class="c-event" />
          <col />
        </colgroup>
        <thead>
          <tr>
            <th>Time</th>
            <th>Type</th>
            <th>Source</th>
            <th class="r">Duration</th>
            <th class="r">Event</th>
            <th>Details</th>
          </tr>
        </thead>
        <tbody>
          {#each cues as c (c.seq)}
            <tr>
              <td class="nowrap" title={dateTime(c.at_ms)}>{ago(c.at_ms)}</td>
              <td class="nowrap">
                <span class="what">{typeName(c)}</span>
                {#if c.encrypted}<span class="muted"> (encrypted)</span>{/if}
                {#if isRunning(c) && running}
                  <span class="warn run"> Running · {running.durationMs != null ? `${clockSpan(running.startMs + running.durationMs - now)} left` : `${clockSpan(now - running.startMs)} so far`}</span>
                {/if}
              </td>
              <td class="nowrap" class:muted={c.source !== 'manual'} data-cue-source={c.source} title={c.source === 'manual' ? 'Inserted by hand on this server' : 'Arrived with the input'}>{sourceWord(c)}</td>
              <td class="r num nowrap">{c.duration_ms != null ? seconds(c.duration_ms) : '-'}</td>
              <td class="r num nowrap">{c.event_id ?? '-'}</td>
              <td class="det">
                <span class="muted" title={c.pts_adjustment ? `pts_adjustment ${c.pts_adjustment}` : undefined}>PID {c.pid}{c.pts != null ? `, PTS ${c.pts}` : c.immediate ? ', immediate' : ''}</span>
                {#each c.segmentations as s, i (i)}
                  <span class="seg-d">{s.type_name}{#if s.upid} <span class="muted">{s.upid_type_name}: <span class="mono">{s.upid}</span></span>{/if}</span>
                {/each}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<style>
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
  p {
    margin: 0;
  }
  .scroll {
    overflow-x: auto;
  }
  .cues {
    width: 100%;
    min-width: 760px;
    table-layout: fixed;
    border-collapse: collapse;
    font-size: var(--t-body);
    font-variant-numeric: tabular-nums;
  }
  .c-time {
    width: 8rem;
  }
  .c-type {
    width: 16rem;
  }
  .c-src {
    width: 5.5rem;
  }
  .c-dur {
    width: 6.5rem;
  }
  .c-event {
    width: 6rem;
  }
  th {
    padding: 0 var(--s-3) var(--s-2);
    border-bottom: 1px solid var(--line-strong);
    color: var(--ink-3);
    font-size: var(--t-meta);
    font-weight: 500;
    text-align: left;
    white-space: nowrap;
  }
  th.r,
  td.r {
    text-align: right;
  }
  th:first-child,
  td:first-child {
    padding-left: 0;
  }
  td {
    padding: 10px var(--s-3);
    border-bottom: 1px solid var(--line);
    vertical-align: baseline;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  tr:last-child td {
    border-bottom: 0;
  }
  .nowrap {
    white-space: nowrap;
  }
  .what {
    font-weight: 600;
  }
  .run {
    font-weight: 600;
  }
  .det {
    white-space: nowrap;
  }
  .seg-d {
    margin-left: var(--s-3);
  }
  .muted {
    color: var(--ink-3);
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
</style>
