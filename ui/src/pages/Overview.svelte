<script lang="ts">
  // Overview: the start page of an operator. From top to bottom: the key figures of this server
  // (streams on air, viewers, traffic, CPU and memory), what is broken right now (or one calm line
  // when nothing is), the channel wall with the live pictures, the traffic and viewer charts of the
  // last hour, and the DVB adapters and multiplexes when the server has them.
  import { onMount } from 'svelte';
  import { snrFraction, snrText, snrTone, STATE_META, tuneOf, tuneParts } from '../lib/adapters';
  import { adapterTitle } from '../lib/adaptersignal';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, bitrateParts, bytes, capital, duration, int, percent } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { featureOn } from '../lib/nav';
  import { prefs } from '../lib/prefs.svelte';
  import { adapterHref, muxHref, settingsHref, streamHref } from '../lib/router.svelte';
  import { restartStream } from '../lib/streamactions';
  import { inputWords } from '../lib/streaminput';
  import { stateSince, trackStates } from '../lib/statesince';
  import { ATTENTION_RANK, degradedReasons, markOf, statusOf, tally, tallyLine, type StatusKey } from '../lib/status';
  import AdapterStateMark from '../lib/components/AdapterStateMark.svelte';
  import AttentionList, { type AttentionItem } from '../lib/components/AttentionList.svelte';
  import ChannelTile from '../lib/components/ChannelTile.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import Heatmap from '../lib/components/Heatmap.svelte';
  import MuxFill from '../lib/components/MuxFill.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import Sparkline from '../lib/components/Sparkline.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';

  const sys = $derived(live.system);
  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);
  const counts = $derived(tally(live.streams));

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

    for (const a of live.adapters) {
      if (!a.enabled || !STATE_META[a.status.state]?.bad) continue;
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

  const peak = (values: number[]) => (values.length > 0 ? Math.max(...values) : 0);
  /** A sparkline only says something with a few points that are not all zero. */
  const moving = (values: number[]) => values.length > 2 && values.some((v) => v > 0);

  const netSeries = $derived<ChartSeries[]>([
    { key: 'in', label: 'In', color: 'var(--series-1)', values: points.ins, area: true, format: (v) => bitrate(v) },
    { key: 'out', label: 'Out', color: 'var(--series-2)', values: points.outs, dash: '6 4', format: (v) => bitrate(v) },
  ]);
  const viewerSeries = $derived<ChartSeries[]>([
    { key: 'clients', label: 'Viewers', color: 'var(--series-1)', values: points.viewers, area: true, format: (v) => int(v) },
  ]);

  const memUsed = $derived(
    sys?.mem_total_bytes != null && sys.mem_available_bytes != null ? sys.mem_total_bytes - sys.mem_available_bytes : null,
  );
  const inRate = $derived(bitrateParts(sys?.in_bps ?? 0));
  const outRate = $derived(bitrateParts(sys?.out_bps ?? 0));

  /** What happened in the last hour: streams with CC errors and streams that lost their signal. */
  const hour = $derived.by(() => {
    const cc = new Set<string>();
    const lost = new Set<string>();
    const from = live.now - HOUR;
    for (const b of live.history) {
      if (b.ts_ms + b.seconds * 1000 < from) continue;
      for (const [id, s] of Object.entries(b.streams)) {
        if (s.no_signal_seconds > 0) lost.add(id);
        else if (s.cc_errors > 0) cc.add(id);
      }
    }
    for (const id of lost) cc.delete(id);
    return { cc: cc.size, lost: lost.size, any: cc.size + lost.size > 0 };
  });
  let showHeatmap = $state(false);

  /** Problem states in words for the first figure, worst first; zero counts left out. */
  const notOnAir = $derived(
    (['offair', 'degraded', 'waiting', 'disabled'] as const)
      .filter((k) => counts[k] > 0)
      .map((k) => ({ key: k, text: `${int(counts[k])} ${k === 'offair' ? 'off air' : k}` })),
  );

  // The channel wall.
  type WallFilter = 'all' | 'problems' | `tag:${string}`;
  let filter = $state<WallFilter>('all');
  let showAll = $state(false);
  /** Tiles shown before "Show all": four rows of six on a wide screen. */
  const WALL_FIRST = 24;

  const tags = $derived([...new Set(live.streams.flatMap((s) => s.tags))].sort());
  const problemCount = $derived(counts.offair + counts.degraded);
  const isProblem = (k: StatusKey) => k === 'offair' || k === 'degraded';

  const wall = $derived.by(() => {
    const f = filter === 'problems' && problemCount === 0 ? 'all' : filter;
    const list = live.streams.filter((s) => {
      if (f === 'problems') return isProblem(statusOf(s));
      if (f.startsWith('tag:')) return s.tags.includes(f.slice(4));
      return true;
    });
    // Broken channels first so they are never hidden behind "Show all"; otherwise config order.
    return list
      .map((s, i) => ({ s, i, r: ATTENTION_RANK[statusOf(s)] }))
      .sort((a, b) => (isProblem(statusOf(a.s)) ? a.r : 9) - (isProblem(statusOf(b.s)) ? b.r : 9) || a.i - b.i)
      .map((x) => x.s);
  });
  const wallShown = $derived(showAll ? wall : wall.slice(0, WALL_FIRST));

  function pickFilter(next: WallFilter) {
    filter = next;
    showAll = false;
  }

  /** The streams figure opens the stream list. */
  function showStreams(next: StatusKey | 'all') {
    prefs.streamFilter = next;
    window.location.hash = '#/streams';
  }

  // The adapters worth a line here: the ones with a problem first, then the others, at most five.
  const ADAPTER_ROWS = 5;
  const adapterRows = $derived(
    live.adapters
      .map((a, i) => ({ a, i, bad: STATE_META[a.status.state]?.bad ? 0 : 1 }))
      .sort((x, y) => x.bad - y.bad || x.i - y.i)
      .slice(0, ADAPTER_ROWS)
      .map((x) => {
        const parts = tuneParts(tuneOf(x.a.id));
        return { a: x.a, title: adapterTitle(x.a.name, parts, x.a.id), tuning: parts.join(' · ') || x.a.tune || '–' };
      }),
  );

  const adapterCounts = $derived.by(() => {
    const enabled = live.adapters.filter((a) => a.enabled);
    const locked = enabled.filter((a) => a.status.state === 'locked').length;
    const bad = enabled.filter((a) => STATE_META[a.status.state]?.bad).length;
    return { enabled: enabled.length, locked, bad };
  });
</script>

<PageHeader title="Overview" />

<div class="pg ov" class:stale={live.stale}>
  <section class="figures" aria-label="Key figures">
    <button type="button" class="fig link" onclick={() => showStreams(counts.offair > 0 ? 'offair' : counts.degraded > 0 ? 'degraded' : 'all')} aria-label="Streams on air: {int(counts.onair + counts.degraded)} of {int(counts.total)}. Open the stream list">
      <span class="label">Streams on air</span>
      <span class="value num"><strong>{int(counts.onair + counts.degraded)}</strong><span class="unit">of {int(counts.total)}</span></span>
      <span class="sub">
        {#if notOnAir.length === 0}
          {counts.total === 0 ? 'No streams configured' : sys ? `Server up ${duration(sys.uptime_s)}` : ''}
        {:else}
          {#each notOnAir as p, i (p.key)}<span class:bad={p.key === 'offair'} class:warn={p.key === 'degraded'}>{p.text}</span>{#if i < notOnAir.length - 1}{', '}{/if}{/each}
        {/if}
      </span>
    </button>

    <a class="fig link" href="#/sessions">
      <span class="label">Viewers</span>
      <span class="value num"><strong>{int(sys?.sessions ?? 0)}</strong>{#if moving(points.viewers)}<span class="spark"><Sparkline values={points.viewers} width={64} height={24} label="Viewers, last hour" /></span>{/if}</span>
      <span class="sub num">{peak(points.viewers) > 0 ? `Peak ${int(Math.round(peak(points.viewers)))} in the last hour` : 'None in the last hour'}</span>
    </a>

    <div class="fig">
      <span class="label">Inbound</span>
      <span class="value num"><strong>{inRate.value}</strong><span class="unit">{inRate.unit}</span>{#if moving(points.ins)}<span class="spark"><Sparkline values={points.ins} width={64} height={24} label="Inbound traffic, last hour" /></span>{/if}</span>
      <span class="sub num">{peak(points.ins) > 0 ? `Peak ${bitrate(peak(points.ins))}` : 'Sum of the active inputs'}</span>
    </div>

    <div class="fig">
      <span class="label">Outbound</span>
      <span class="value num"><strong>{outRate.value}</strong><span class="unit">{outRate.unit}</span>{#if moving(points.outs)}<span class="spark"><Sparkline values={points.outs} width={64} height={24} color="var(--series-2)" label="Outbound traffic, last hour" /></span>{/if}</span>
      <span class="sub num">{peak(points.outs) > 0 ? `Peak ${bitrate(peak(points.outs))}` : 'UDP, SRT and HTTP outputs'}</span>
    </div>

    {#if sys?.cpu_percent != null || sys?.host_cpu_percent != null}
      <a class="fig link" href="#/system">
        <span class="label">CPU, gammity</span>
        <span class="value num"><strong>{sys?.cpu_percent != null ? Math.round(sys.cpu_percent) : '–'}</strong><span class="unit">%</span><span class="spark"><Sparkline values={live.cpuHistory} width={64} height={24} max={100} label="CPU use, last minute" /></span></span>
        <span class="sub num">Host {percent(sys?.host_cpu_percent)}{#if sys?.load_1 != null}, load {sys.load_1.toFixed(2)}{/if}</span>
      </a>
    {/if}

    {#if sys?.rss_bytes != null || memUsed != null}
      <a class="fig link" href="#/system">
        <span class="label">Memory, gammity</span>
        <span class="value num">
          {#if sys?.rss_bytes != null}
            {@const m = bytes(sys.rss_bytes).split(' ')}
            <strong>{m[0]}</strong><span class="unit">{m[1]}</span>
          {:else}
            <strong>–</strong>
          {/if}
          {#if memUsed != null && sys?.mem_total_bytes}
            <span class="meter" title="Host memory in use" aria-hidden="true"><span style:width="{Math.min(100, (memUsed / sys.mem_total_bytes) * 100)}%"></span></span>
          {/if}
        </span>
        <span class="sub num">
          {#if memUsed != null && sys?.mem_total_bytes}Host {bytes(memUsed)} of {bytes(sys.mem_total_bytes)}{:else}Host memory unknown{/if}
        </span>
      </a>
    {/if}
  </section>

  <div class="status">
    {#if items.length > 0}
      <section aria-labelledby="att-h" class="attention">
        <h2 id="att-h">Needs attention<span class="n num">{int(items.length)}</span></h2>
        <AttentionList {items} now={live.now} limit={8} />
      </section>
    {/if}
    <div class="line">
      {#if items.length === 0 && live.loaded}
        <span class="ok" role="status">
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="8" fill="var(--onair)" /><path d="M4.6 8.2l2.2 2.2 4.6-4.7" fill="none" stroke="#fff" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" /></svg>
          {#if counts.total > 0 && counts.onair === counts.total}
            <strong>All {int(counts.total)} streams on air</strong>
          {:else}
            <strong>Nothing needs attention</strong>
            {#if counts.total > 0}<span class="t-small">{tallyLine(counts)}</span>{/if}
          {/if}
        </span>
        {#if adapterCounts.enabled > 0}<span class="t-small sep">{int(adapterCounts.locked)} of {int(adapterCounts.enabled)} adapters locked</span>{/if}
      {/if}
      {#if live.historyLoaded}
        <span class="hour" class:sep={items.length === 0 && live.loaded} aria-label="Errors, last hour">
          {#if hour.any}
            <span class="t-small">Last hour:</span>
            {#if hour.lost > 0}<span class="hchip lost num">{int(hour.lost)} {hour.lost === 1 ? 'stream' : 'streams'} lost signal</span>{/if}
            {#if hour.cc > 0}<span class="hchip cc num">{int(hour.cc)} {hour.cc === 1 ? 'stream' : 'streams'} with CC errors</span>{/if}
            <button type="button" class="linkbtn" aria-expanded={showHeatmap} onclick={() => (showHeatmap = !showHeatmap)}>{showHeatmap ? 'Hide minutes' : 'Show minutes'}</button>
          {:else}
            <span class="t-small">No errors in the last hour</span>
          {/if}
        </span>
      {/if}
    </div>
    {#if showHeatmap && hour.any}
      <Heatmap buckets={live.history} now={live.now} total={live.streams.length} {names} />
    {/if}
  </div>

  <section class="channels" aria-labelledby="ch-h">
    <div class="head">
      <h2 id="ch-h">Channels<span class="n num">{int(wall.length)}</span></h2>
      <div class="tools">
        {#if problemCount > 0}
          <div class="seg" role="group" aria-label="Show channels">
            <button type="button" aria-pressed={filter !== 'problems'} onclick={() => pickFilter('all')}>All</button>
            <button type="button" aria-pressed={filter === 'problems'} onclick={() => pickFilter('problems')}>Problems <span class="num">{int(problemCount)}</span></button>
          </div>
        {/if}
        {#if tags.length > 0 && featureOn(live.configRaw, 'tags')}
          <label class="tagpick">
            <span class="sr-only">Tag</span>
            <select
              value={filter.startsWith('tag:') ? filter : ''}
              onchange={(e) => pickFilter(((e.currentTarget as HTMLSelectElement).value || 'all') as WallFilter)}
            >
              <option value="">Any tag</option>
              {#each tags as t (t)}<option value="tag:{t}">{t}</option>{/each}
            </select>
          </label>
        {/if}
        {#if featureOn(live.configRaw, 'mosaic')}<a class="more t-small" href="#/mosaic">Open mosaic</a>{/if}
      </div>
    </div>
    {#if wallShown.length > 0}
      <div class="wall">
        {#each wallShown as row (row.id)}
          <ChannelTile {row} />
        {/each}
      </div>
      {#if wall.length > WALL_FIRST}
        <button type="button" class="btn secondary showall" onclick={() => (showAll = !showAll)} aria-expanded={showAll}>
          {showAll ? 'Show fewer' : `Show all ${int(wall.length)} channels`}
        </button>
      {/if}
    {:else}
      <p class="t-small">{live.loaded ? (live.streams.length === 0 ? 'No streams yet.' : 'No channel matches this filter.') : 'Loading the streams.'}</p>
    {/if}
  </section>

  <section class="charts">
    <div class="chart">
      <div class="chead">
        <h2>Traffic, last hour</h2>
      </div>
      <Chart
        times={points.times}
        series={netSeries}
        {domain}
        height={220}
        left={{ kind: 'rate' }}
        empty="The first data points arrive within a minute."
        label="Inbound and outbound bandwidth in the last hour"
      />
    </div>
    <div class="chart">
      <div class="chead">
        <h2>Viewers, last hour</h2>
      </div>
      <Chart
        times={points.times}
        series={viewerSeries}
        {domain}
        height={220}
        left={{ kind: 'count', minTop: 4 }}
        empty="The first data points arrive within a minute."
        label="Viewers in the last hour"
      />
    </div>
  </section>

  {#if live.adapters.length > 0}
    <section aria-labelledby="ad-h">
      <h2 id="ad-h" class="lh">DVB adapters<span class="n num">{int(adapterCounts.locked)} of {int(adapterCounts.enabled)} locked</span><a class="more t-small" href="#/adapters">All adapters ({int(live.adapters.length)})</a></h2>
      <ul class="rows adapters">
        {#each adapterRows as { a, title, tuning } (a.id)}
          {@const sig = a.status.signal}
          <li>
            <a class="rname narrow" href={adapterHref(a.id)} title={title}>{title}</a>
            <span class="lockcell">
              <AdapterStateMark state={a.status.state} />
              {#if a.status.state !== 'disabled'}<span class="t-small since num">for {duration(Math.max(0, (live.now - a.status.since_ms) / 1000))}</span>{/if}
            </span>
            <span class="t-small num tuning" title={tuning}>{tuning}</span>
            <span class="num t-small cn">
              {#if sig && (sig.snr_db != null || sig.snr_pct != null)}
                <span class="k">C/N</span> {snrText(sig)}
                <Meter fraction={snrFraction(sig, a.system)} text="" label="Carrier to noise" tone={snrTone(sig, a.system)} width={44} />
              {/if}
            </span>
            <span class="num rnum">{a.status.state === 'locked' || a.status.state === 'scanning' ? bitrate(a.status.bitrate_bps) : ''}</span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  {#if live.muxes.length > 0}
    <section aria-labelledby="mx-h">
      <h2 id="mx-h" class="lh">Multiplexes<a class="more t-small" href="#/multiplexes">All multiplexes</a></h2>
      <ul class="rows muxes">
        {#each live.muxes as m (m.id)}
          <li>
            <a class="rname narrow" href={muxHref(m.id)}>{m.name}</a>
            <span><StatusMark status={m.status} /></span>
            <span class="mfill"><MuxFill payload={m.payload_bps} si={m.si_bps} eit={m.eit_bps} nulls={m.null_bps} target={m.target_bitrate_bps} height={8} /></span>
            <span class="rnum num">{m.status === 'off' ? '–' : bitrate(m.bitrate_bps)} <span class="t-meta">of {bitrate(m.target_bitrate_bps)}</span></span>
            <span class="rnum num">{int(m.services_running)} of {int(m.services_total)} <span class="t-meta">on air</span></span>
          </li>
        {/each}
      </ul>
    </section>
  {/if}
</div>

<style>
  .ov {
    gap: var(--s-6);
    padding-bottom: var(--s-7);
  }
  h2 {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
  }
  .n {
    color: var(--ink-3);
    font-weight: 500;
    font-size: var(--t-body);
  }
  .more {
    margin-left: auto;
    color: var(--navy);
    font-weight: 500;
    text-decoration: none;
  }
  .more:hover {
    text-decoration: underline;
  }

  /* Key figures: one band, hairline dividers, no cards. */
  .figures {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    border-top: 1px solid var(--line);
    border-bottom: 1px solid var(--line);
  }
  .fig {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
    padding: var(--s-4) var(--s-5) var(--s-4) var(--s-5);
    border: 0;
    border-left: 1px solid var(--line);
    background: none;
    font: inherit;
    text-align: left;
    color: var(--ink);
    text-decoration: none;
  }
  .fig:first-child {
    border-left: 0;
    padding-left: 0;
  }
  .fig.link {
    cursor: pointer;
  }
  @media (hover: hover) {
    .fig.link:hover .label {
      color: var(--navy);
    }
  }
  .label {
    font-size: var(--t-meta);
    line-height: 18px;
    font-weight: 500;
    color: var(--ink-2);
  }
  .value {
    display: flex;
    align-items: baseline;
    gap: 5px;
    margin-top: 2px;
    white-space: nowrap;
  }
  .value strong {
    font-size: 30px;
    line-height: 36px;
    font-weight: 600;
    letter-spacing: -0.02em;
    font-stretch: var(--w-narrow);
  }
  .unit {
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink-2);
  }
  .sub {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--t-meta);
    line-height: 18px;
    color: var(--ink-3);
  }
  .sub .bad {
    color: var(--alarm);
    font-weight: 600;
  }
  .sub .warn {
    color: var(--warn);
    font-weight: 600;
  }
  .spark {
    display: inline-grid;
    margin-left: auto;
    padding-left: var(--s-2);
    align-self: center;
  }
  .meter {
    margin-left: auto;
    align-self: center;
    flex-shrink: 0;
    width: 56px;
    height: 4px;
    border-radius: 2px;
    background: var(--line);
    overflow: hidden;
  }
  .meter span {
    display: block;
    height: 100%;
    background: var(--ink-3);
  }

  /* Status. */
  .attention h2 {
    margin-bottom: var(--s-2);
  }
  .status {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    margin-top: calc(-1 * var(--s-2));
  }
  .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .line:empty {
    display: none;
  }
  .ok {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .ok strong {
    font-weight: 600;
  }
  .hour {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .sep::before {
    content: '';
    display: inline-block;
    width: 1px;
    height: 14px;
    margin-right: var(--s-1);
    background: var(--line-strong);
    vertical-align: -2px;
  }
  .hchip {
    font-size: var(--t-meta);
    font-weight: 500;
  }
  .hchip.lost {
    color: var(--alarm);
  }
  .hchip.cc {
    color: var(--warn);
  }
  .linkbtn {
    all: unset;
    cursor: pointer;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .linkbtn:hover {
    text-decoration: underline;
  }
  .linkbtn:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
  }

  /* Channel wall. */
  .channels .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    margin-bottom: var(--s-4);
  }
  .tools {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
    margin-left: auto;
  }
  .tools .more {
    margin-left: var(--s-1);
  }
  .tagpick select {
    height: 32px;
    padding: 0 var(--s-2);
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
    color: var(--ink);
    font: inherit;
  }
  .wall {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(176px, 1fr));
    gap: var(--s-5) var(--s-4);
  }
  .showall {
    margin-top: var(--s-5);
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }

  /* Charts. */
  .charts {
    display: grid;
    grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
    gap: var(--s-6);
  }
  .chead {
    margin-bottom: var(--s-3);
  }

  /* Adapters and multiplexes: quiet rows. */
  .lh {
    margin-bottom: var(--s-2);
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .rows li {
    display: grid;
    align-items: center;
    gap: var(--s-1) var(--s-4);
    min-height: 38px;
    border-top: 1px solid var(--line);
  }
  .adapters li {
    /* Tight columns that stay together instead of stretching over a wide window. */
    grid-template-columns: minmax(9rem, 14rem) 9.5rem minmax(12rem, 22rem) 10rem 6.5rem;
    justify-content: start;
  }
  .lockcell,
  .cn {
    display: inline-flex;
    align-items: center;
    gap: var(--s-2);
    white-space: nowrap;
  }
  .since,
  .cn .k {
    color: var(--ink-3);
  }
  .tuning {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink-2);
  }
  .muxes li {
    grid-template-columns: minmax(10rem, 1.2fr) 7rem minmax(8rem, 2fr) minmax(9rem, 1fr) minmax(7rem, 0.8fr);
  }
  .rname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  .rname:hover,
  .rname:focus-visible {
    color: var(--navy);
    text-decoration: underline;
  }
  .rnum {
    text-align: right;
    white-space: nowrap;
  }

  @media (max-width: 1100px) {
    .charts {
      grid-template-columns: minmax(0, 1fr);
      gap: var(--s-5);
    }
  }
  @media (max-width: 900px) {
    .rows li {
      grid-template-columns: minmax(0, 1fr) auto;
      padding: var(--s-2) 0;
    }
    .mfill {
      grid-column: 1 / -1;
    }
    .adapters li > :nth-child(3),
    .adapters li > :nth-child(4) {
      grid-column: 1 / -1;
    }
    .adapters li > :nth-child(5):empty {
      display: none;
    }
  }
  @media (max-width: 640px) {
    .ov {
      gap: var(--s-5);
    }
    .figures {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
    .fig,
    .fig:first-child {
      padding: var(--s-3) var(--s-3);
      border-left: 0;
      border-top: 1px solid var(--line);
    }
    .fig:nth-child(-n + 2) {
      border-top: 0;
    }
    .fig:nth-child(even) {
      border-left: 1px solid var(--line);
    }
    .fig:nth-child(odd) {
      padding-left: 0;
    }
    .value strong {
      font-size: 24px;
      line-height: 30px;
    }
    .spark,
    .meter {
      display: none;
    }
    .wall {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: var(--s-4) var(--s-3);
    }
  }
</style>
