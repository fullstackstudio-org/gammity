<script lang="ts">
  // Overview: the start page. It answers one question: is anything off air or degraded right now,
  // and why. The status board counts and shows every stream, Needs attention lists what is broken
  // (streams, adapters, softcams, multiplexes) with the cause and since when, the heatmap shows
  // the last hour of errors, and traffic and multiplexes sit below.
  import { onMount } from 'svelte';
  import { STATE_META } from '../lib/adapters';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, capital, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { prefs } from '../lib/prefs.svelte';
  import { adapterHref, muxHref, settingsHref, streamHref } from '../lib/router.svelte';
  import { restartStream } from '../lib/streamactions';
  import { inputWords } from '../lib/streaminput';
  import { stateSince, trackStates } from '../lib/statesince';
  import {
    ATTENTION_RANK,
    degradedReasons,
    markOf,
    statusOf,
    type StatusKey,
  } from '../lib/status';
  import AttentionList, { type AttentionItem } from '../lib/components/AttentionList.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import Heatmap from '../lib/components/Heatmap.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import StatusBoard from '../lib/components/StatusBoard.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';

  const sys = $derived(live.system);
  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);

  // The adapter and softcam lists only flow while a page watches them.
  onMount(() => {
    live.watchAdapters();
    live.watchCas();
    return () => {
      live.unwatchAdapters();
      live.unwatchCas();
    };
  });

  $effect.pre(() => trackStates(live.streams, live.now));

  /** Streams that wait for their signal count as a problem after this long. */
  const WAIT_GRACE_MS = 30_000;

  const items = $derived.by((): AttentionItem[] => {
    const rows: { rank: number; item: AttentionItem }[] = [];
    const operate = auth.canOperate;

    for (const s of live.streams) {
      const key = statusOf(s);
      if (key !== 'offair' && key !== 'degraded' && !(key === 'waiting' && s.status === 'starting')) continue;
      const since = stateSince(s.id, key);
      if (key === 'waiting' && (since === null || live.now - since < WAIT_GRACE_MS)) continue;
      const input = inputWords(s)?.text;
      const cause =
        key === 'offair'
          ? `${s.issue ? capital(s.issue) : 'No signal'}${input ? ` (${input})` : ''}`
          : key === 'degraded'
            ? capital(degradedReasons(s).join(', '))
            : 'Waiting for the first signal';
      rows.push({
        rank: ATTENTION_RANK[key],
        item: {
          key: `stream:${s.id}`,
          state: markOf(s),
          word: key === 'offair' ? 'Off air' : undefined,
          kind: 'Stream',
          name: s.name,
          cause,
          sinceMs: since,
          href: streamHref(s.id),
          action: 'Open',
          extra: key === 'offair' && operate && s.enabled ? { label: 'Restart', run: () => void restartStream(s.id, s.name) } : undefined,
        },
      });
    }

    for (const id of live.adapterOrder) {
      const a = live.adapterRows[id];
      if (!a || !a.enabled || !STATE_META[a.status.state]?.bad) continue;
      rows.push({
        rank: 0.5,
        item: {
          key: `adapter:${a.id}`,
          state: 'error',
          kind: 'Adapter',
          name: a.name || a.id,
          cause: a.status.error ? capital(a.status.error) : STATE_META[a.status.state].label,
          sinceMs: a.status.since_ms,
          href: adapterHref(a.id),
          action: 'Open adapter',
        },
      });
    }

    for (const c of live.softcams) {
      if (!c.enabled || (c.state !== 'down' && c.state !== 'login_failed')) continue;
      rows.push({
        rank: 0.6,
        item: {
          key: `softcam:${c.id}`,
          state: 'error',
          kind: 'Softcam',
          name: c.name || c.id,
          cause: c.last_error ? capital(c.last_error) : c.state === 'login_failed' ? 'Login failed' : 'Not connected',
          href: settingsHref('dvb'),
          action: 'Open settings',
        },
      });
    }

    for (const m of live.muxes) {
      if (!m.enabled || m.status !== 'error') continue;
      rows.push({
        rank: 0.7,
        item: {
          key: `mux:${m.id}`,
          state: 'error',
          kind: 'Multiplex',
          name: m.name,
          cause: m.issue ? capital(m.issue) : 'No service on air',
          href: muxHref(m.id),
          action: 'Open',
        },
      });
    }

    // Worst first; within a rank the order of the config (stable).
    return rows.sort((a, b) => a.rank - b.rank).map((r) => r.item);
  });

  const HOUR = 60 * 60_000;
  const domain = $derived<[number, number]>([live.now - HOUR, live.now]);

  /** Closed minutes plus the live numbers as the last point, so the line reaches "now". */
  const points = $derived.by(() => {
    const times = live.history.map((b) => b.ts_ms + (b.seconds * 1000) / 2);
    const viewers = live.history.map((b) => b.fleet.clients);
    const ins = live.history.map((b) => b.fleet.in_bps);
    const outs = live.history.map((b) => b.fleet.out_bps);
    if (sys && times.length > 0) {
      times.push(live.now);
      viewers.push(sys.sessions);
      ins.push(sys.in_bps);
      outs.push(sys.out_bps);
    }
    return { times, viewers, ins, outs };
  });

  const netSeries = $derived<ChartSeries[]>([
    { key: 'in', label: 'In', color: 'var(--series-1)', values: points.ins, area: true, format: (v) => bitrate(v) },
    { key: 'out', label: 'Out', color: 'var(--series-2)', values: points.outs, dash: '6 4', format: (v) => bitrate(v) },
  ]);
  const viewerSeries = $derived<ChartSeries[]>([
    { key: 'clients', label: 'Viewers', color: 'var(--series-1)', values: points.viewers, area: true, format: (v) => int(v) },
  ]);

  /** A count on the board opens the stream list on that state. */
  function showStreams(next: StatusKey | 'all') {
    prefs.streamFilter = next;
    window.location.hash = '#/streams';
  }
</script>

<PageHeader title="Overview" />

<div class="pg" class:stale={live.stale}>
  <StatusBoard rows={live.streams} onfilter={showStreams} />

  <section aria-labelledby="att-h" class="block">
    <h2 id="att-h">Needs attention{#if items.length > 0}<span class="n num">{int(items.length)}</span>{/if}</h2>
    <AttentionList {items} now={live.now} limit={12} emptyTitle={live.streams.length > 0 ? `All ${int(live.streams.length)} streams on air.` : 'Nothing needs attention.'} />
  </section>

  <section class="block" aria-label="Errors, last hour">
    <Heatmap title="Errors, last hour" buckets={live.history} now={live.now} total={live.streams.length} {names} />
  </section>

  <section class="traffic">
    <div class="block">
      <h2>Traffic, last hour</h2>
      <Chart
        times={points.times}
        series={netSeries}
        {domain}
        height={180}
        left={{ kind: 'rate' }}
        empty="The first data points arrive within a minute."
        label="Inbound and outbound bandwidth in the last hour"
      />
    </div>
    <div class="block">
      <h2>Viewers{#if sys}<span class="n num">{int(sys.sessions)}</span>{/if}</h2>
      <Chart
        times={points.times}
        series={viewerSeries}
        {domain}
        height={180}
        left={{ kind: 'count', minTop: 4 }}
        empty="The first data points arrive within a minute."
        label="Viewers in the last hour"
      />
    </div>
  </section>

  {#if live.muxes.length > 0}
    <section class="block" aria-label="Multiplexes">
      <h2>Multiplexes <a class="all t-small" href="#/multiplexes">All multiplexes</a></h2>
      <ul class="muxes">
        {#each live.muxes as m (m.id)}
          <li>
            <a class="mname narrow" href={muxHref(m.id)}>{m.name}</a>
            <span class="mstate"><StatusMark status={m.status} /></span>
            <span class="mfill"><MuxFill payload={m.payload_bps} si={m.si_bps} eit={m.eit_bps} nulls={m.null_bps} target={m.target_bitrate_bps} height={8} /></span>
            <span class="mnum num">{m.status === 'off' ? '-' : bitrate(m.bitrate_bps)} <span class="t-meta">of {bitrate(m.target_bitrate_bps)}</span></span>
            <span class="mnum num">{int(m.services_running)} of {int(m.services_total)} <span class="t-meta">on air</span></span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}
</div>

<style>
  .pg {
    padding-bottom: var(--s-6);
  }
  .block h2 {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
    margin-bottom: var(--s-2);
  }
  .n {
    color: var(--ink-2);
    font-weight: 500;
    font-size: var(--t-body);
  }
  .traffic {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
    gap: var(--s-6);
  }
  .all {
    margin-left: auto;
    font-weight: 400;
  }
  .muxes {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .muxes li {
    display: grid;
    grid-template-columns: minmax(10rem, 1.2fr) 6rem minmax(8rem, 2fr) minmax(9rem, 1fr) minmax(7rem, 0.8fr);
    align-items: center;
    gap: var(--s-1) var(--s-4);
    min-height: 36px;
    border-top: 1px solid var(--line);
  }
  .muxes li:first-child {
    border-top: 0;
  }
  .mname {
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  .mname:hover,
  .mname:focus-visible {
    color: var(--navy);
    text-decoration: underline;
  }
  @media (max-width: 1100px) {
    .traffic {
      grid-template-columns: minmax(0, 1fr);
      gap: var(--s-5);
    }
  }
  @media (max-width: 900px) {
    .muxes li {
      grid-template-columns: minmax(0, 1fr) auto;
      padding: var(--s-2) 0;
    }
    .mfill {
      grid-column: 1 / -1;
    }
  }
</style>
