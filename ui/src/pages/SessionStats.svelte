<script lang="ts">
  // Viewing statistics: who watched what, for how long and how much, from the session records
  // the server keeps (docs/statistics.md). A date range and filters drive everything on the page:
  // the totals, a chart per day, the summary table (grouped by what you pick), the raw session
  // list (operators and administrators only: it holds addresses and players) and the CSV export.
  import type { SessionRecord, SessionRecords, SessionSummary, SummaryRow } from '../lib/api-types';
  import { api, errorText, fetchBinary } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bytes, countryName, dateTime, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';

  type Dim = 'day' | 'stream' | 'user' | 'package' | 'protocol' | 'country';
  type Metric = 'peak' | 'watch' | 'sessions';

  const DAY = 86_400_000;
  const DIMS: { key: Dim; label: string }[] = [
    { key: 'day', label: 'Day' },
    { key: 'stream', label: 'Stream' },
    { key: 'user', label: 'User' },
    { key: 'package', label: 'Package' },
    { key: 'protocol', label: 'Protocol' },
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
  const todayMs = () => dayMs(dayText(Date.now()));
  const dayLabel = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', timeZone: 'UTC' });

  let to = $state(dayText(Date.now()));
  let from = $state(dayText(todayMs() - 6 * DAY));
  let groupBy = $state<Dim[]>(['day']);
  let stream = $state('');
  let protocol = $state('');
  let user = $state('');
  let pack = $state('');
  let country = $state('');
  let metric = $state<Metric>('peak');

  let summary = $state<SessionSummary | null>(null);
  let daily = $state<SessionSummary | null>(null);
  let byCountry = $state<SessionSummary | null>(null);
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
    if (pack.trim()) q.set('package', pack.trim());
    // Country codes (`NL, BE`), or `none` for sessions without a known country.
    if (country.trim()) q.set('country', country.trim());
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
    const perCountry = new URLSearchParams(q);
    perCountry.set('group_by', 'country');
    const recordQuery = new URLSearchParams(q);
    recordQuery.set('limit', String(PAGE));
    try {
      const [s, d, c, r] = await Promise.all([
        api.get<SessionSummary>(`/stats/summary?${grouped}`),
        api.get<SessionSummary>(`/stats/summary?${perDay}`),
        api.get<SessionSummary>(`/stats/summary?${perCountry}`),
        canSeeRecords ? api.get<SessionRecords>(`/stats/sessions?${recordQuery}`) : Promise.resolve(null),
      ]);
      if (mine !== seq) return;
      summary = s;
      daily = d;
      byCountry = c;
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
    void [from, to, groupBy.join(','), stream, protocol, user, pack, country, canSeeRecords];
    clearTimeout(timer);
    timer = setTimeout(() => void refresh(), 250);
    return () => clearTimeout(timer);
  });

  function setRange(days: number) {
    to = dayText(Date.now());
    from = dayText(todayMs() - (days - 1) * DAY);
  }

  function thisMonth() {
    const now = new Date();
    to = dayText(Date.now());
    from = dayText(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), 1));
  }

  function toggleDim(dim: Dim) {
    groupBy = groupBy.includes(dim) ? groupBy.filter((d) => d !== dim) : DIMS.map((d) => d.key).filter((k) => k === dim || groupBy.includes(k));
  }

  function clearFilters() {
    stream = '';
    protocol = '';
    user = '';
    pack = '';
    country = '';
  }
  const filtering = $derived(
    stream !== '' || protocol !== '' || user.trim() !== '' || pack.trim() !== '' || country.trim() !== '',
  );

  // ---- summary table -----------------------------------------------------------------------

  type SortKey = Dim | 'sessions' | 'unique_users' | 'watch_seconds' | 'avg_watch_seconds' | 'bytes' | 'peak_concurrent';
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
    { key: 'watch_seconds', label: 'Watch time' },
    { key: 'avg_watch_seconds', label: 'Average' },
    { key: 'bytes', label: 'Data' },
    { key: 'peak_concurrent', label: 'Peak viewers' },
  ];

  /** What a group key shows: stream names instead of ids, "(none)" for an empty key. */
  function keyText(dim: Dim, value: string): string {
    if (dim === 'stream') return names[value] ? `${names[value]} (${value})` : value;
    if (dim === 'protocol') return protocolName(value);
    if (dim === 'country') return value === '' ? '(unknown)' : `${value} (${countryName(value)})`;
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

  /** The countries of the range, biggest first, the unknown ones last; at most ten rows. */
  const countries = $derived.by(() => {
    const rows = (byCountry?.rows ?? []).slice().sort((a, b) => b.sessions - a.sessions);
    const known = rows.filter((r) => (r.country ?? '') !== '');
    const unknown = rows.find((r) => (r.country ?? '') === '');
    const total = byCountry?.totals.sessions ?? 0;
    return { top: known.slice(0, 10), more: Math.max(0, known.length - 10), unknown, total, hasKnown: known.length > 0 };
  });

  const totals = $derived(summary?.totals ?? null);
  const streamOptions = $derived(live.streams.map((s) => ({ id: s.id, name: s.name })));
  const ended = (r: SessionRecord) => Date.parse(r.ended_at);
</script>

<div class="stats" class:loading>
  <form class="controls panel" onsubmit={(e) => e.preventDefault()}>
    <div class="row">
      <label class="pick">
        <span class="t-label">From</span>
        <input class="field" type="date" bind:value={from} max={to} aria-label="From date" />
      </label>
      <label class="pick">
        <span class="t-label">To</span>
        <input class="field" type="date" bind:value={to} min={from} aria-label="To date" />
      </label>
      <div class="ranges" role="group" aria-label="Quick ranges">
        <button type="button" class="chip" onclick={() => setRange(1)}>Today</button>
        <button type="button" class="chip" onclick={() => setRange(7)}>7 days</button>
        <button type="button" class="chip" onclick={() => setRange(30)}>30 days</button>
        <button type="button" class="chip" onclick={thisMonth}>This month</button>
      </div>
      <span class="t-small tz">Days are UTC.</span>
      <div class="grow"></div>
      {#if canSeeRecords}
        <button type="button" class="btn" onclick={download} disabled={downloading || !rangeOk}>
          {downloading ? 'Preparing…' : 'Download CSV'}
        </button>
      {/if}
    </div>
    <div class="row">
      <div class="chips" role="group" aria-label="Group by">
        <span class="t-label">Group by</span>
        {#each DIMS as dim (dim.key)}
          <button type="button" class="chip" aria-pressed={groupBy.includes(dim.key)} onclick={() => toggleDim(dim.key)}>
            {dim.label}
          </button>
        {/each}
      </div>
    </div>
    <div class="row">
      <label class="pick">
        <span class="t-label">Stream</span>
        <span class="pickbox">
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
        </span>
      </label>
      <label class="pick">
        <span class="t-label">Protocol</span>
        <select class="field" bind:value={protocol} aria-label="Protocol">
          <option value="">All protocols</option>
          {#each Object.entries(PROTOCOLS) as [key, label] (key)}
            <option value={key}>{label}</option>
          {/each}
        </select>
      </label>
      <label class="pick">
        <span class="t-label">User</span>
        <input class="field" type="search" bind:value={user} placeholder="User or token name" aria-label="User" />
      </label>
      <label class="pick">
        <span class="t-label">Package</span>
        <input class="field" type="search" bind:value={pack} placeholder="Package" aria-label="Package" />
      </label>
      <label class="pick">
        <span class="t-label">Country</span>
        <input
          class="field narrow"
          type="search"
          bind:value={country}
          placeholder="NL, BE or none"
          aria-label="Country codes, or none for sessions without a known country"
        />
      </label>
      {#if filtering}<button type="button" class="link" onclick={clearFilters}>Clear filters</button>{/if}
    </div>
  </form>

  {#if !rangeOk}
    <p class="note">Pick a start date that is not after the end date.</p>
  {:else if failure}
    <p class="note bad" role="alert">Could not load the statistics. {failure}</p>
  {/if}

  {#if totals}
    <dl class="tiles" aria-label="Totals for the selected range">
      <div class="tile"><dt class="t-label">Sessions</dt><dd class="num">{int(totals.sessions)}</dd></div>
      <div class="tile"><dt class="t-label">Unique users</dt><dd class="num">{int(totals.unique_users)}</dd></div>
      <div class="tile"><dt class="t-label">Watch time</dt><dd class="num">{duration(totals.watch_seconds)}</dd></div>
      <div class="tile"><dt class="t-label">Average session</dt><dd class="num">{duration(totals.avg_watch_seconds)}</dd></div>
      <div class="tile"><dt class="t-label">Data sent</dt><dd class="num">{bytes(totals.bytes)}</dd></div>
      <div class="tile"><dt class="t-label">Peak viewers</dt><dd class="num">{int(totals.peak_concurrent)}</dd></div>
    </dl>
  {/if}

  <section class="panel" aria-label="Per day">
    <div class="panel-head">
      <span>Per day</span>
      <div class="seg" role="group" aria-label="Chart metric">
        <button type="button" aria-pressed={metric === 'peak'} onclick={() => (metric = 'peak')}>Peak viewers</button>
        <button type="button" aria-pressed={metric === 'watch'} onclick={() => (metric = 'watch')}>Watch time</button>
        <button type="button" aria-pressed={metric === 'sessions'} onclick={() => (metric = 'sessions')}>Sessions</button>
      </div>
    </div>
    <div class="chartbox">
      <Chart
        times={chartDays}
        series={chart.series}
        domain={[chartDays[0] ?? 0, chartDays[chartDays.length - 1] ?? 1]}
        xStep={chart.step}
        xLabel={(ms) => dayLabel.format(new Date(ms))}
        empty="No sessions in this range."
        label="Sessions per day"
      />
    </div>
  </section>

  <section class="panel" aria-label="By country">
    <div class="panel-head">
      <span>By country</span>
      <span class="t-small">From the GeoIP database when each session started.</span>
    </div>
    {#if countries.hasKnown}
      <table class="tbl">
        <thead>
          <tr><th>Country</th><th class="r">Sessions</th><th class="r">Users</th><th class="r">Watch time</th><th class="share">Share of sessions</th></tr>
        </thead>
        <tbody>
          {#each countries.top as row (row.country)}
            <tr>
              <td>{keyText('country', row.country ?? '')}</td>
              <td class="r num">{int(row.sessions)}</td>
              <td class="r num">{int(row.unique_users)}</td>
              <td class="r num">{duration(row.watch_seconds)}</td>
              <td class="share">
                <span class="bar" aria-hidden="true"><span style:width="{countries.total ? (row.sessions / countries.total) * 100 : 0}%"></span></span>
                <span class="num">{countries.total ? Math.round((row.sessions / countries.total) * 100) : 0}%</span>
              </td>
            </tr>
          {/each}
          {#if countries.unknown}
            <tr class="muted">
              <td>(unknown)</td>
              <td class="r num">{int(countries.unknown.sessions)}</td>
              <td class="r num">{int(countries.unknown.unique_users)}</td>
              <td class="r num">{duration(countries.unknown.watch_seconds)}</td>
              <td class="share"><span class="num">{countries.total ? Math.round((countries.unknown.sessions / countries.total) * 100) : 0}%</span></td>
            </tr>
          {/if}
        </tbody>
      </table>
      {#if countries.more > 0}
        <p class="note">{countries.more} more {countries.more === 1 ? 'country' : 'countries'}: group the summary below by country to see them all.</p>
      {/if}
    {:else}
      <p class="note pad">
        {#if loading}Loading…{:else}No country data in this range. Set <code>settings.geoip.database</code> to a MaxMind-format database to record where viewers connect from.{/if}
      </p>
    {/if}
  </section>

  <section class="panel scroll" aria-label="Summary">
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
  </section>

  {#if canSeeRecords}
    <section class="panel scroll" aria-label="Sessions">
      <div class="panel-head"><span>Sessions</span><span class="t-small">Newest first. Addresses and players are only shown to operators and administrators.</span></div>
      <table class="tbl">
        <thead>
          <tr>
            <th>Ended</th><th>Stream</th><th>Protocol</th><th>User</th><th>IP address</th><th>Country</th><th>Player</th>
            <th class="r">Duration</th><th class="r">Data</th><th>Reason</th>
          </tr>
        </thead>
        <tbody>
          {#each records as r (r.id)}
            <tr>
              <td class="num" title={r.ended_at}>{dateTime(ended(r))}</td>
              <td>{r.stream_name || r.stream}<div class="mono muted">{r.stream}</div></td>
              <td><span class="tag kind">{protocolName(r.protocol)}</span></td>
              <td>{r.user ?? '-'}</td>
              <td class="mono">{r.ip ?? '-'}</td>
              <td class="mono" title={r.country ? countryName(r.country) : 'Unknown country'}>{r.country ?? '-'}</td>
              <td class="ua muted" title={r.user_agent ?? ''}>{r.user_agent ?? '-'}</td>
              <td class="r num">{duration(r.duration_s)}</td>
              <td class="r num">{bytes(r.bytes)}</td>
              <td>{REASONS[r.end_reason] ?? r.end_reason}</td>
            </tr>
          {:else}
            <tr><td colspan="10" class="empty">{loading ? 'Loading…' : 'No sessions in this range.'}</td></tr>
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
</div>

<style>
  .stats {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .stats.loading {
    cursor: progress;
  }
  .controls {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 16px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 14px;
  }
  .grow {
    flex: 1;
  }
  .pickbox {
    display: inline-block;
    min-width: 200px;
  }
  .pick {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .ranges,
  .chips {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .tz {
    white-space: nowrap;
  }
  .narrow {
    width: 11rem;
  }
  .pad {
    padding: 12px 16px;
  }
  .share {
    min-width: 12rem;
  }
  .share .bar {
    display: inline-block;
    width: 8rem;
    height: 8px;
    margin-right: 8px;
    vertical-align: middle;
    background: var(--surface-2);
    border-radius: 4px;
    overflow: hidden;
  }
  .share .bar > span {
    display: block;
    height: 100%;
    background: var(--accent);
  }
  .tiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(10.5rem, 1fr));
    gap: 12px;
    margin: 0;
  }
  .tile {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 10px 14px;
  }
  .tile dd {
    margin: 2px 0 0;
    font-size: 22px;
    font-weight: 600;
  }
  .chartbox {
    padding: 12px 16px 8px;
  }
  .scroll {
    overflow-x: auto;
  }
  .dir {
    font-size: 10px;
    margin-left: 4px;
  }
  .muted {
    color: var(--muted);
  }
  .ua {
    max-width: 20rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
  }
  .empty {
    padding: 28px 16px !important;
    text-align: center;
    color: var(--muted);
  }
  .more {
    display: flex;
    justify-content: center;
    padding: 12px;
    border-top: 1px solid var(--line);
  }
  .note {
    margin: 0;
    padding: 0 2px;
    color: var(--muted);
    font-size: 14px;
  }
  .note.bad {
    color: var(--alarm);
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
    text-decoration: underline;
    font-size: 14px;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
</style>
