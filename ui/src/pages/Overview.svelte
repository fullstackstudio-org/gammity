<script lang="ts">
  // Overview: the home page. Fleet tiles, two charts of the last hour and the error heatmap.
  import { bitrate, bitrateParts, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { prefs } from '../lib/prefs.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import Heatmap from '../lib/components/Heatmap.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import { muxHref } from '../lib/router.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';

  const sys = $derived(live.system);
  const total = $derived(sys?.streams_total ?? live.streams.length);
  const onair = $derived(sys?.streams_onair ?? 0);
  const errors = $derived(sys?.streams_error ?? 0);
  const clients = $derived(sys?.sessions ?? 0);
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));

  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);

  const HOUR = 60 * 60_000;
  const domain = $derived<[number, number]>([live.now - HOUR, live.now]);

  /** Closed minutes plus the live numbers as the last point, so the line reaches "now". */
  const points = $derived.by(() => {
    const times = live.history.map((b) => b.ts_ms + (b.seconds * 1000) / 2);
    const onairs = live.history.map((b) => b.fleet.onair);
    const viewers = live.history.map((b) => b.fleet.clients);
    const ins = live.history.map((b) => b.fleet.in_bps);
    const outs = live.history.map((b) => b.fleet.out_bps);
    if (sys && times.length > 0) {
      times.push(live.now);
      onairs.push(onair);
      viewers.push(clients);
      ins.push(sys.in_bps);
      outs.push(sys.out_bps);
    }
    return { times, onairs, viewers, ins, outs };
  });


  const countSeries = $derived<ChartSeries[]>([
    {
      key: 'onair',
      label: 'Streams online',
      color: 'var(--accent)',
      values: points.onairs,
      area: true,
      format: (v) => int(v),
    },
    {
      key: 'clients',
      label: 'Viewers',
      color: 'var(--series2)',
      values: points.viewers,
      axis: 'r',
      dash: '6 4',
      format: (v) => int(v),
    },
  ]);

  const netSeries = $derived<ChartSeries[]>([
    {
      key: 'in',
      label: 'In',
      color: 'var(--accent)',
      values: points.ins,
      area: true,
      format: (v) => bitrate(v),
    },
    {
      key: 'out',
      label: 'Out',
      color: 'var(--series2)',
      values: points.outs,
      dash: '6 4',
      format: (v) => bitrate(v),
    },
  ]);

  const onairSpark = $derived(live.history.map((b) => b.fleet.onair));
  const clientSpark = $derived(live.history.map((b) => b.fleet.clients));

  function showStreams(filter: 'all' | 'onair' | 'error') {
    prefs.streamFilter = filter;
    window.location.hash = '#/streams';
  }
</script>

<PageHeader title="Overview" context="Fleet health now and over the last hour." />

<div class="page" class:stale={live.stale}>
  <section class="fleet panel" aria-label="Summary">
    <div class="stat">
      <div class="t-label">Streams online</div>
      <div class="big num">{int(onair)}<span class="of"> of {int(total)}</span></div>
      <div class="foot">
        <button type="button" class="link" onclick={() => showStreams('onair')}>Show online streams</button>
        <Sparkline values={onairSpark} width={86} height={24} label="Streams online, last hour" />
      </div>
    </div>

    <div class="stat" class:alarm={errors > 0}>
      <div class="t-label">Streams with errors</div>
      <div class="big num" class:bad={errors > 0}>
        {#if errors > 0}
          <svg width="16" height="16" viewBox="0 0 10 10" aria-hidden="true" class="shape"><rect x="0.75" y="0.75" width="8.5" height="8.5" fill="var(--alarm)" /></svg>
        {/if}
        {int(errors)}
      </div>
      <div class="foot">
        {#if errors > 0}
          <button type="button" class="link bad" onclick={() => showStreams('error')}>Show streams with errors</button>
        {:else}
          <span class="ok">
            <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><circle cx="5" cy="5" r="4.5" fill="var(--onair)" /></svg>
            All clear
          </span>
        {/if}
      </div>
    </div>

    <div class="stat">
      <div class="t-label">Viewers</div>
      <div class="big num">{int(clients)}</div>
      <div class="foot">
        <span class="t-small">Active sessions</span>
        <Sparkline values={clientSpark} width={86} height={24} label="Viewers, last hour" />
      </div>
    </div>

    <div class="stat">
      <div class="t-label">Bandwidth</div>
      <div class="bw">
        <div>
          <span class="dir">In</span>
          <span class="mid num">{inRate.value}</span>
          <span class="unit">{inRate.unit}</span>
        </div>
        <div>
          <span class="dir">Out</span>
          <span class="mid num">{outRate.value}</span>
          <span class="unit">{outRate.unit}</span>
        </div>
      </div>
    </div>
  </section>

  {#if live.muxes.length > 0}
    <section class="panel" aria-label="Multiplexes">
      <div class="panel-head">
        Multiplexes
        <a class="t-small sub" href="#/multiplexes">All multiplexes</a>
      </div>
      <ul class="muxes">
        {#each live.muxes as m (m.id)}
          <li class="st-{m.status}">
            <a class="mname display" href={muxHref(m.id)}>{m.name}</a>
            <span class="mstate"><StatusMark status={m.status} /></span>
            <span class="mfill"><MuxFill payload={m.payload_bps} si={m.si_bps} eit={m.eit_bps} nulls={m.null_bps} target={m.target_bitrate_bps} height={8} /></span>
            <span class="mnum num">{m.status === 'off' ? '-' : bitrate(m.bitrate_bps)} <span class="t-small">of {bitrate(m.target_bitrate_bps)}</span></span>
            <span class="mnum num">{int(m.services_running)} of {int(m.services_total)} <span class="t-small">services</span></span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  <section class="charts">
    <div class="panel">
      <div class="panel-head">Streams and viewers, last hour</div>
      <div class="body">
        <Chart
          times={points.times}
          series={countSeries}
          {domain}
          left={{ kind: 'count', minTop: 4 }}
          right={{ kind: 'count', minTop: 4 }}
          empty="The first data points arrive within a minute."
          label="Streams online and viewers in the last hour"
        />
      </div>
    </div>
    <div class="panel">
      <div class="panel-head">Network, last hour</div>
      <div class="body">
        <Chart
          times={points.times}
          series={netSeries}
          {domain}
          left={{ kind: 'rate' }}
          empty="The first data points arrive within a minute."
          label="Inbound and outbound bandwidth in the last hour"
        />
      </div>
    </div>
  </section>

  <section class="panel">
    <div class="panel-head">
      Error heatmap, last hour
      <span class="t-small sub">One cell per minute. Only channels with errors are listed.</span>
    </div>
    <div class="body">
      <Heatmap buckets={live.history} now={live.now} {total} {names} />
    </div>
  </section>
</div>

<style>
  .page {
    display: flex;
    flex-direction: column;
    gap: 18px;
    padding: 20px 28px 0;
  }
  .page.stale {
    opacity: 0.8;
  }
  .fleet {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
  }
  .stat {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-height: 118px;
    padding: 14px 22px 12px;
  }
  .stat.alarm {
    background: color-mix(in srgb, var(--alarm) 7%, var(--surface));
  }
  .stat + .stat {
    border-left: 1px solid var(--line);
  }
  .big,
  .mid {
    font-family: var(--font-display);
  }
  .big {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 2px;
    font-size: 46px;
    font-weight: 600;
    line-height: 1.1;
    letter-spacing: -0.01em;
  }
  .big.bad {
    color: var(--alarm);
  }
  .of {
    font-size: 16px;
    font-weight: 500;
    color: var(--muted);
    letter-spacing: 0;
    margin-left: -4px;
    align-self: flex-end;
    padding-bottom: 5px;
  }
  .foot {
    display: flex;
    align-items: flex-end;
    justify-content: space-between;
    gap: 10px;
    margin-top: auto;
    padding-top: 8px;
    min-height: 32px;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
    font-size: 13.5px;
    font-weight: 500;
  }
  .link:hover {
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .link.bad {
    color: var(--alarm);
  }
  .ok {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    color: var(--onair);
    font-size: 13.5px;
    font-weight: 500;
  }
  .bw {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 8px;
  }
  .bw > div {
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  .dir {
    width: 28px;
    color: var(--muted);
    font-size: 13.5px;
    font-weight: 500;
  }
  .mid {
    font-size: 32px;
    font-weight: 600;
    line-height: 1.1;
  }
  .unit {
    color: var(--muted);
    font-size: 14px;
  }
  .charts {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }
  .body {
    padding: 14px 16px 12px;
  }
  .sub {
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
    grid-template-columns: minmax(10rem, 1.2fr) 7rem minmax(8rem, 2fr) minmax(9rem, 1fr) minmax(8rem, 0.8fr);
    align-items: center;
    gap: 6px 16px;
    padding: 9px 16px;
    border-top: 1px solid var(--line);
    box-shadow: inset 3px 0 0 var(--idle);
  }
  .muxes li:first-child {
    border-top: 0;
  }
  .muxes li.st-onair {
    box-shadow: inset 3px 0 0 var(--onair);
  }
  .muxes li.st-starting {
    box-shadow: inset 3px 0 0 var(--caution);
  }
  .muxes li.st-error {
    box-shadow: inset 3px 0 0 var(--alarm);
  }
  .mname {
    font-size: 17px;
    font-weight: 600;
    color: var(--ink);
    text-decoration: none;
  }
  .mname:hover,
  .mname:focus-visible {
    color: var(--accent);
  }
  .mstate {
    font-size: 13.5px;
  }
  .mnum {
    font-size: 14px;
  }
  @media (max-width: 900px) {
    .muxes li {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .mfill {
      grid-column: 1 / -1;
    }
  }
  @media (max-width: 1100px) {
    .fleet {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .stat:nth-child(3) {
      border-left: 0;
    }
    .stat:nth-child(n + 3) {
      border-top: 1px solid var(--line);
    }
    .charts {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 560px) {
    .fleet {
      grid-template-columns: minmax(0, 1fr);
    }
    .stat + .stat {
      border-left: 0;
      border-top: 1px solid var(--line);
    }
  }
</style>
