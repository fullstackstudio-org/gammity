<script lang="ts">
  // Viewing statistics: who watched what, for how long and how much, from the session records
  // the server keeps (docs/statistics.md). A date range and filters drive everything on the page:
  // the totals, a chart per day, the summary table (grouped by what you pick), the raw session
  // list (operators and administrators only: it holds addresses and players) and the CSV export.
  import type { SessionRecord, SessionRecords, SessionSummary, SummaryRow } from '../lib/api-types';
  import { api, errorText, fetchBinary } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, bytes, dateTime, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import DateRange, { presetRange } from '../lib/components/DateRange.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import GeoAttribution from '../lib/components/GeoAttribution.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import { countryLabel, countryName } from '../lib/countries';

  type Dim = 'day' | 'stream' | 'user' | 'protocol' | 'client' | 'country';
  type Metric = 'peak' | 'watch' | 'sessions';

  const DAY = 86_400_000;
  const DIMS: { key: Dim; label: string }[] = [
    { key: 'day', label: 'Day' },
    { key: 'stream', label: 'Stream' },
    { key: 'user', label: 'User' },
    { key: 'protocol', label: 'Protocol' },
    { key: 'client', label: 'Client' },
    { key: 'country', label: 'Country' },
  ];
  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', icecast: 'Radio' };
  const REASONS: Record<string, string> = {
    client_closed: 'Client left',
    stream_stopped: 'Stream stopped',
    access_revoked: 'Access revoked',
    timeout: 'Idle timeout',
    shutdown: 'Server shutdown',
    slow_consumer: 'Too slow',
    closed_by_admin: 'Closed by admin',
    max_duration: 'Time limit',
    other: 'Other',
  };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;
  const PAGE = 50;

  const dayText = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  const dayMs = (text: string) => Date.parse(`${text}T00:00:00Z`);
  const dayLabel = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', timeZone: 'UTC' });

  const initial = presetRange('7d');
  let from = $state(initial.from);
  let to = $state(initial.to);
  let groupBy = $state<Dim[]>(['day']);
  let stream = $state('');
  let protocol = $state('');
  let user = $state('');
  let client = $state('');
  let metric = $state<Metric>('peak');

  let summary = $state<SessionSummary | null>(null);
  let daily = $state<SessionSummary | null>(null);
  let records = $state<SessionRecord[]>([]);
  let cursor = $state<string | null>(null);
  let loading = $state(false);
  let moreLoading = $state(false);
  let failure = $state<string | null>(null);
  let downloading = $state(false);
  let seq = 0;

  const canSeeRecords = $derived(auth.canOperate);
  const rangeOk = $derived(from !== '' && to !== '' && from <= to);
  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);

  /** The filters and the range as a query string (without the grouping). */
  function filterQuery(): URLSearchParams {
    const q = new URLSearchParams({ from, to });
    if (stream) q.set('stream', stream);
    if (protocol) q.set('protocol', protocol);
    if (user.trim()) q.set('user', user.trim());
    if (client.trim()) q.set('client', client.trim());
    return q;
  }

  async function refresh() {
    const mine = ++seq;
    if (!rangeOk) return;
    loading = true;
    failure = null;
    const q = filterQuery();
    const grouped = new URLSearchParams(q);
    if (groupBy.length > 0) grouped.set('group_by', groupBy.join(','));
    const perDay = new URLSearchParams(q);
    perDay.set('group_by', 'day');
    const recordQuery = new URLSearchParams(q);
    recordQuery.set('limit', String(PAGE));
    try {
      const [s, d, r] = await Promise.all([
        api.get<SessionSummary>(`/stats/summary?${grouped}`),
        api.get<SessionSummary>(`/stats/summary?${perDay}`),
        canSeeRecords ? api.get<SessionRecords>(`/stats/sessions?${recordQuery}`) : Promise.resolve(null),
      ]);
      if (mine !== seq) return;
      summary = s;
      daily = d;
      records = r?.records ?? [];
      cursor = r?.next_cursor ?? null;
    } catch (e) {
      if (mine === seq) failure = errorText(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  async function more() {
    if (!cursor || moreLoading) return;
    moreLoading = true;
    const q = filterQuery();
    q.set('limit', String(PAGE));
    q.set('cursor', cursor);
    const mine = seq;
    try {
      const page = await api.get<SessionRecords>(`/stats/sessions?${q}`);
      if (mine !== seq) return;
      records = [...records, ...page.records];
      cursor = page.next_cursor ?? null;
    } catch (e) {
      toasts.show('bad', `Could not load more sessions. ${errorText(e)}`);
    } finally {
      moreLoading = false;
    }
  }

  // Reload whenever the range, the grouping or a filter changes. Typing in a text filter waits a
  // moment, so one request is not sent per key.
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    void [from, to, groupBy.join(','), stream, protocol, user, client, canSeeRecords];
    clearTimeout(timer);
    timer = setTimeout(() => void refresh(), 250);
    return () => clearTimeout(timer);
  });

  function toggleDim(dim: Dim) {
    groupBy = groupBy.includes(dim) ? groupBy.filter((d) => d !== dim) : DIMS.map((d) => d.key).filter((k) => k === dim || groupBy.includes(k));
  }

  function clearFilters() {
    stream = '';
    protocol = '';
    user = '';
    client = '';
  }
  const filtering = $derived(
    stream !== '' || protocol !== '' || user.trim() !== '' || client.trim() !== '',
  );
  const activeFilters = $derived((stream !== '' ? 1 : 0) + (protocol !== '' ? 1 : 0) + (user.trim() !== '' ? 1 : 0) + (client.trim() !== '' ? 1 : 0));

  // The Filters popover: closes on a click elsewhere and on Escape.
  let filtersOpen = $state(false);
  let filtersEl = $state<HTMLDivElement>();
  function away(e: PointerEvent) {
    if (filtersOpen && filtersEl && !filtersEl.contains(e.target as Node)) filtersOpen = false;
  }

  // ---- summary table -----------------------------------------------------------------------

  type SortKey = Dim | 'sessions' | 'unique_users' | 'streams' | 'watch_seconds' | 'avg_watch_seconds' | 'bytes' | 'avg_bitrate_bps' | 'peak_concurrent';
  let sortKey = $state<SortKey | null>(null);
  let sortDir = $state<1 | -1>(1);

  function keyOf(row: SummaryRow, dim: Dim): string {
    return (row[dim] ?? '') as string;
  }

  const rows = $derived.by(() => {
    const list = summary?.rows ?? [];
    if (!sortKey) return list;
    const key = sortKey;
    const dir = sortDir;
    return list.slice().sort((a, b) => {
      const x = (DIMS.some((d) => d.key === key) ? keyOf(a, key as Dim) : a[key as keyof SummaryRow]) as string | number;
      const y = (DIMS.some((d) => d.key === key) ? keyOf(b, key as Dim) : b[key as keyof SummaryRow]) as string | number;
      if (typeof x === 'number' && typeof y === 'number') return (x - y) * dir;
      return String(x).localeCompare(String(y)) * dir;
    });
  });

  function sortBy(key: SortKey) {
    if (sortKey === key) sortDir = sortDir === 1 ? -1 : 1;
    else {
      sortKey = key;
      // Numbers start with the biggest, names with the first.
      sortDir = DIMS.some((d) => d.key === key) ? 1 : -1;
    }
  }
  const ariaSort = (key: SortKey): 'ascending' | 'descending' | 'none' =>
    sortKey !== key ? 'none' : sortDir === 1 ? 'ascending' : 'descending';
  const arrow = (key: SortKey) => (sortKey === key ? (sortDir === 1 ? '▲' : '▼') : '');

  const METRICS: { key: SortKey; label: string }[] = [
    { key: 'sessions', label: 'Sessions' },
    { key: 'unique_users', label: 'Users' },
    { key: 'streams', label: 'Channels' },
    { key: 'watch_seconds', label: 'Watch time' },
    { key: 'avg_watch_seconds', label: 'Average' },
    { key: 'bytes', label: 'Data' },
    { key: 'avg_bitrate_bps', label: 'Average rate' },
    { key: 'peak_concurrent', label: 'Peak viewers' },
  ];

  /** What a group key shows: stream names instead of ids, "(none)" for an empty key. */
  function keyText(dim: Dim, value: string): string {
    if (dim === 'stream') return names[value] ? `${names[value]} (${value})` : value;
    if (dim === 'protocol') return protocolName(value);
    if (dim === 'client') return value === '' ? '(not listed)' : value;
    if (dim === 'country') return value === '' ? '(unknown)' : `${countryLabel(value)} ${countryName(value)}`;
    return value === '' ? '(none)' : value;
  }

  function metricText(key: SortKey, row: SummaryRow): string {
    const v = row[key as keyof SummaryRow] as number;
    switch (key) {
      case 'watch_seconds':
      case 'avg_watch_seconds':
        return duration(v);
      case 'bytes':
        return bytes(v);
      case 'avg_bitrate_bps':
        return v > 0 ? bitrate(v) : '-';
      default:
        return int(v);
    }
  }

  // ---- chart -------------------------------------------------------------------------------

  /** The days of the range (at least two, so the chart has a line). */
  const chartDays = $derived.by(() => {
    if (!rangeOk) return [];
    let first = dayMs(from);
    const last = dayMs(to);
    if (last - first < DAY) first = last - DAY;
    const out: number[] = [];
    for (let t = first; t <= last; t += DAY) out.push(t);
    return out;
  });

  const chart = $derived.by(() => {
    const byDay = new Map((daily?.rows ?? []).map((r) => [r.day ?? '', r]));
    const value = (t: number): number => {
      const r = byDay.get(dayText(t));
      if (!r) return 0;
      return metric === 'peak' ? r.peak_concurrent : metric === 'watch' ? Math.round(r.watch_seconds / 60) : r.sessions;
    };
    const values = chartDays.map(value);
    const series: ChartSeries[] = [
      metric === 'peak'
        ? { key: 'peak', label: 'Peak viewers', color: 'var(--accent)', values, area: true, format: (v) => int(v) }
        : metric === 'watch'
          ? { key: 'watch', label: 'Watch time', color: 'var(--accent)', values, area: true, format: (v) => duration(v * 60) }
          : { key: 'sessions', label: 'Sessions', color: 'var(--accent)', values, area: true, format: (v) => int(v) },
    ];
    const step = Math.max(1, Math.ceil(chartDays.length / 8)) * DAY;
    return { series, step };
  });

  // ---- CSV ---------------------------------------------------------------------------------

  async function download() {
    if (downloading || !rangeOk) return;
    downloading = true;
    try {
      const response = await fetchBinary(`/api/v1/stats/export.csv?${filterQuery()}`);
      if (!response.ok) {
        const message = await response
          .json()
          .then((b: { error?: { message?: string } }) => b.error?.message)
          .catch(() => undefined);
        throw new Error(message ?? `HTTP ${response.status}`);
      }
      const blob = await response.blob();
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download = `gammity-sessions-${from.replaceAll('-', '')}-${to.replaceAll('-', '')}.csv`;
      document.body.append(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (e) {
      toasts.show('bad', `Could not download the CSV. ${errorText(e)}`);
    } finally {
      downloading = false;
    }
  }

  const totals = $derived(summary?.totals ?? null);
  const streamOptions = $derived(live.streams.map((s) => ({ id: s.id, name: s.name })));
  const ended = (r: SessionRecord) => Date.parse(r.ended_at);
</script>

<svelte:window onpointerdown={away} />

<div class="stats" class:loading>
  <div class="bar">
    <DateRange bind:from bind:to />
    <div class="seg" role="group" aria-label="Group by">
      {#each DIMS as dim (dim.key)}
        <button type="button" aria-pressed={groupBy.includes(dim.key)} onclick={() => toggleDim(dim.key)}>{dim.label}</button>
      {/each}
    </div>
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="pop" bind:this={filtersEl} onkeydown={(e) => { if (filtersOpen && e.key === 'Escape') { e.stopPropagation(); filtersOpen = false; } }}>
      <button type="button" class="btn" aria-expanded={filtersOpen} aria-controls="stats-filters" onclick={() => (filtersOpen = !filtersOpen)}>
        <Icon name="filter" size={16} /> Filters{#if activeFilters > 0}<span class="cnt num">{activeFilters}</span>{/if}
      </button>
      {#if filtersOpen}
        <div id="stats-filters" class="float panel-f" role="group" aria-label="Filters">
          <div class="f">
            <span class="t-label">Stream</span>
            <SearchableSelect
              id="stats-stream"
              label="Stream"
              options={streamOptions.map((s) => ({ value: s.id, detail: s.name && s.name !== s.id ? s.name : undefined }))}
              bind:value={() => stream || undefined, (v) => (stream = v ?? '')}
              clearable
              noneLabel="All streams"
              placeholder="All streams"
              mono
            />
          </div>
          <label class="f">
            <span class="t-label">Protocol</span>
            <select class="field" bind:value={protocol} aria-label="Protocol">
              <option value="">All protocols</option>
              {#each Object.entries(PROTOCOLS) as [key, label] (key)}
                <option value={key}>{label}</option>
              {/each}
            </select>
          </label>
          <label class="f">
            <span class="t-label">User</span>
            <input class="field" type="search" bind:value={user} placeholder="User or token name" aria-label="User" />
          </label>
          <label class="f">
            <span class="t-label">Client</span>
            <input class="field" type="search" bind:value={client} placeholder="Client name" aria-label="Client" />
          </label>
          {#if filtering}<button type="button" class="btn small" onclick={clearFilters}>Clear filters</button>{/if}
        </div>
      {/if}
    </div>
    <span class="sp"></span>
    <span class="t-small tz">Days are UTC.</span>
    {#if canSeeRecords}
      <button type="button" class="btn" onclick={download} disabled={downloading || !rangeOk}>
        <Icon name="download" size={16} /> {downloading ? 'Preparing…' : 'Download CSV'}
      </button>
    {/if}
  </div>

  {#if !rangeOk}
    <p class="note">Pick a start date that is not after the end date.</p>
  {:else if failure}
    <p class="note bad" role="alert">Could not load the statistics. {failure}</p>
  {/if}

  {#if totals && totals.sessions === 0 && !loading && rangeOk}
    <EmptyState art="sessions" title="No sessions in this range." text={filtering ? 'Try another range or clear the filters.' : 'Try a longer range.'}>
      {#if filtering}<button type="button" class="btn" onclick={clearFilters}>Clear filters</button>{/if}
    </EmptyState>
  {:else}
    {#if totals}
      <dl class="totals" aria-label="Totals for the selected range">
        <div class="tot"><dd class="num">{int(totals.sessions)}</dd><dt>sessions</dt></div>
        <div class="tot"><dd class="num">{int(totals.unique_users)}</dd><dt>users</dt></div>
        <div class="tot"><dd class="num">{duration(totals.watch_seconds)}</dd><dt>watched</dt></div>
        <div class="tot"><dd class="num">{duration(totals.avg_watch_seconds)}</dd><dt>per session</dt></div>
        <div class="tot"><dd class="num">{bytes(totals.bytes)}</dd><dt>sent</dt></div>
        <div class="tot"><dd class="num">{int(totals.peak_concurrent)}</dd><dt>peak viewers</dt></div>
      </dl>
    {/if}

    <section class="block" aria-label="Per day">
      <div class="bhead">
        <h2>Per day</h2>
        <div class="seg" role="group" aria-label="Chart metric">
          <button type="button" aria-pressed={metric === 'peak'} onclick={() => (metric = 'peak')}>Peak viewers</button>
          <button type="button" aria-pressed={metric === 'watch'} onclick={() => (metric = 'watch')}>Watch time</button>
          <button type="button" aria-pressed={metric === 'sessions'} onclick={() => (metric = 'sessions')}>Sessions</button>
        </div>
      </div>
      <Chart
        times={chartDays}
        series={chart.series}
        domain={[chartDays[0] ?? 0, chartDays[chartDays.length - 1] ?? 1]}
        height={190}
        xStep={chart.step}
        xLabel={(ms) => dayLabel.format(new Date(ms))}
        empty="No sessions in this range."
        label="Sessions per day"
      />
    </section>

    <section class="block scroll" aria-label="Summary">
      <table class="tbl">
        <thead>
          <tr>
            {#each groupBy as dim (dim)}
              <th aria-sort={ariaSort(dim)}>
                <button type="button" onclick={() => sortBy(dim)}>
                  {DIMS.find((d) => d.key === dim)?.label}<span class="dir" aria-hidden="true">{arrow(dim)}</span>
                </button>
              </th>
            {/each}
            {#each METRICS as m (m.key)}
              <th class="r" aria-sort={ariaSort(m.key)}>
                <button type="button" onclick={() => sortBy(m.key)}>
                  {m.label}<span class="dir" aria-hidden="true">{arrow(m.key)}</span>
                </button>
              </th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each rows as row, i (i)}
            <tr>
              {#each groupBy as dim (dim)}
                <td>{keyText(dim, keyOf(row, dim))}</td>
              {/each}
              {#each METRICS as m (m.key)}
                <td class="r num">{metricText(m.key, row)}</td>
              {/each}
            </tr>
          {:else}
            <tr>
              <td colspan={groupBy.length + METRICS.length} class="empty">
                {#if loading}Loading…{:else if groupBy.length === 0}Pick what to group by to see rows. The totals above cover everything selected.{:else}No sessions in this range.{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if summary?.truncated}
        <p class="note">There are more groups than are shown. Narrow the range or the grouping.</p>
      {/if}
      {#if groupBy.includes('country') || records.some((r) => r.country)}<GeoAttribution />{/if}
    </section>

    {#if canSeeRecords}
      <section class="block scroll" aria-label="Sessions">
        <div class="bhead"><h2>Sessions</h2><span class="t-small">Newest first. Addresses and players are only shown to operators and administrators.</span></div>
        <table class="tbl">
          <thead>
            <tr>
              <th>Ended</th><th>Stream</th><th>Protocol</th><th>Client</th><th>User</th><th>IP address</th><th>Country</th><th>Player</th>
              <th class="r">Duration</th><th class="r">Data</th><th>Reason</th>
            </tr>
          </thead>
          <tbody>
            {#each records as r (r.id)}
              <tr>
                <td class="num" title={r.ended_at}>{dateTime(ended(r))}</td>
                <td>{r.stream_name || r.stream}<div class="mono muted">{r.stream}{r.rendition ? ` · ${r.rendition}` : ''}</div></td>
                <td><span class="tag kind">{protocolName(r.protocol)}</span></td>
                <td>{r.client ?? (r.client_claimed ? '' : '-')}{#if r.client_claimed && r.client_claimed !== r.client}<div class="muted" title="The name the client gave itself; it is not checked">{r.client_claimed} (claimed)</div>{/if}</td>
                <td>{r.user ?? '-'}</td>
                <td class="mono">{r.ip ?? '-'}</td>
                <td title={r.country ? countryName(r.country) : ''}>{r.country ? countryLabel(r.country) : '-'}</td>
                <td class="ua muted" title={r.user_agent ?? ''}>{r.user_agent ?? r.client_app ?? '-'}</td>
                <td class="r num">{duration(r.duration_s)}</td>
                <td class="r num">{bytes(r.bytes)}</td>
                <td>{REASONS[r.end_reason] ?? r.end_reason}</td>
              </tr>
            {:else}
              <tr><td colspan="11" class="empty">{loading ? 'Loading…' : 'No sessions in this range.'}</td></tr>
            {/each}
          </tbody>
        </table>
        {#if cursor}
          <div class="more">
            <button type="button" class="btn" onclick={more} disabled={moreLoading}>{moreLoading ? 'Loading…' : 'Show more'}</button>
          </div>
        {/if}
      </section>
    {:else}
      <p class="note">The list of single sessions, with addresses and players, is only shown to operators and administrators.</p>
    {/if}
  {/if}
</div>

<style>
  .stats {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
  }
  .stats.loading {
    cursor: progress;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-3);
  }
  .sp {
    flex: 1;
  }
  .tz {
    white-space: nowrap;
  }
  .pop {
    position: relative;
  }
  .cnt {
    min-width: 18px;
    padding: 0 5px;
    border-radius: 4px;
    background: var(--navy);
    color: var(--on-navy);
    font-size: var(--t-meta);
    line-height: 18px;
    text-align: center;
  }
  .panel-f {
    position: absolute;
    z-index: 40;
    top: calc(100% + 6px);
    left: 0;
    width: 300px;
    max-width: calc(100vw - 32px);
    padding: var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    transform-origin: top left;
    animation: pop 160ms var(--ease-out);
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.97);
    }
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  /* The totals are one line of type, not tiles. */
  .totals {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1) var(--s-5);
    margin: 0;
  }
  .tot {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
  }
  .tot dd {
    margin: 0;
    font-size: var(--t-figure);
    line-height: 24px;
    font-weight: 600;
    font-stretch: var(--w-narrow);
  }
  .tot dt {
    color: var(--ink-2);
  }
  .bhead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    margin-bottom: var(--s-2);
  }
  .bhead .seg,
  .bhead .t-small {
    margin-left: auto;
  }
  .scroll {
    overflow-x: auto;
  }
  .dir {
    font-size: 10px;
    margin-left: 4px;
  }
  .muted {
    color: var(--ink-2);
  }
  .ua {
    max-width: 20rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--t-meta);
  }
  .empty {
    padding: var(--s-5) var(--s-4) !important;
    text-align: center;
    color: var(--ink-2);
  }
  .more {
    display: flex;
    justify-content: center;
    padding: var(--s-3);
    border-top: 1px solid var(--line);
  }
  .note {
    margin: 0;
    color: var(--ink-2);
  }
  .note.bad {
    color: var(--alarm);
  }
</style>
