<script lang="ts">
  // Viewing statistics: who watched what, for how long and how much, from the session records
  // the server keeps (docs/statistics.md). A date range and filters drive everything on the page:
  // the key figures, one chart over the period, a few ranked lists (streams, clients, countries,
  // protocols), the detailed table (grouped by what you pick), the raw session list (operators
  // and administrators only: it holds addresses and players) and the CSV export. Days and hours
  // are those of the server's time zone, which the summary names.
  import type { SessionRecord, SessionRecords, SessionSummary, SummaryRow } from '../lib/api-types';
  import { api, errorText, fetchBinary } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { bitrate, bitrateParts, bytes, duration, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import Chart, { type ChartSeries } from '../lib/components/Chart.svelte';
  import DateRange, { PRESETS, presetRange } from '../lib/components/DateRange.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import GeoAttribution from '../lib/components/GeoAttribution.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import RankedList, { type RankRow } from '../lib/components/RankedList.svelte';
  import StatStrip, { type Figure } from '../lib/components/StatStrip.svelte';
  import { countryLabel, countryName } from '../lib/countries';

  type Dim = 'day' | 'stream' | 'user' | 'protocol' | 'client' | 'country';
  type Metric = 'sessions' | 'peak' | 'watch';

  const HOUR = 3_600_000;
  const DAY = 24 * HOUR;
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
    replaced_by_newer_session: 'Replaced by a newer session',
    viewer_limit: 'Viewer over its stream limit',
    token_bound: 'Token bound to another client',
    timeout: 'Idle timeout',
    shutdown: 'Server shutdown',
    slow_consumer: 'Too slow',
    closed_by_admin: 'Closed by admin',
    max_duration: 'Time limit',
    other: 'Other',
  };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;
  const PAGE = 50;
  /** Rows of the detailed table shown before "Show all". */
  const DETAIL_ROWS = 25;
  /** A range of this many days or fewer is charted per hour. */
  const HOURLY_DAYS = 2;

  const dayText = (ms: number) => new Date(ms).toISOString().slice(0, 10);
  const dayMs = (text: string) => Date.parse(`${text}T00:00:00Z`);
  const dayLabel = new Intl.DateTimeFormat('en-GB', { day: '2-digit', month: 'short', timeZone: 'UTC' });

  const initial = presetRange('7d');
  let from = $state(initial.from);
  let to = $state(initial.to);
  /** The zone the server counts days in; known after the first answer. */
  let zone = $state<string | null>(null);
  let groupBy = $state<Dim[]>(['day']);
  let stream = $state('');
  let protocol = $state('');
  let user = $state('');
  let client = $state('');
  let metric = $state<Metric>('sessions');
  let detailSearch = $state('');
  let detailAll = $state(false);

  /** Summaries by what they group by ("day", "stream", "stream,user", ...). */
  let groups = $state.raw<Record<string, SessionSummary>>({});
  let records = $state<SessionRecord[]>([]);
  let cursor = $state<string | null>(null);
  let loading = $state(false);
  let loaded = $state(false);
  let moreLoading = $state(false);
  let failure = $state<string | null>(null);
  let downloading = $state(false);
  let seq = 0;

  const canSeeRecords = $derived(auth.canOperate);
  const rangeOk = $derived(from !== '' && to !== '' && from <= to);
  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);
  const sessionsConfig = $derived(
    (live.configRaw as { settings?: { sessions?: { enabled?: boolean; retention_days?: number } } } | null)?.settings?.sessions,
  );
  const recordsOff = $derived(sessionsConfig?.enabled === false);

  /** Hours when the range is one or two days, else days. */
  const hourly = $derived(rangeOk && (dayMs(to) - dayMs(from)) / DAY + 1 <= HOURLY_DAYS);
  const bucket = $derived<'hour' | 'day'>(hourly ? 'hour' : 'day');
  const detailKey = $derived(groupBy.join(','));

  /** The filters and the range as a query string (without the grouping). */
  function filterQuery(): URLSearchParams {
    const q = new URLSearchParams({ from, to });
    if (stream) q.set('stream', stream);
    if (protocol) q.set('protocol', protocol);
    if (user.trim()) q.set('user', user.trim());
    if (client.trim()) q.set('client', client.trim());
    return q;
  }

  /** The preset the current range is, in the zone it was counted in, moves along to the new zone. */
  function rezone(before: string | undefined, after: string) {
    for (const p of PRESETS) {
      const a = presetRange(p.key, new Date(), before);
      if (a.from === from && a.to === to) {
        const b = presetRange(p.key, new Date(), after);
        from = b.from;
        to = b.to;
        return;
      }
    }
  }

  async function refresh() {
    const mine = ++seq;
    if (!rangeOk) return;
    loading = true;
    failure = null;
    const q = filterQuery();
    const keys = [...new Set([bucket, 'stream', 'client', 'country', 'protocol', ...(detailKey ? [detailKey] : [])])];
    const recordQuery = new URLSearchParams(q);
    recordQuery.set('limit', String(PAGE));
    try {
      const [summaries, r] = await Promise.all([
        Promise.all(keys.map((k) => api.get<SessionSummary>(`/stats/summary?${new URLSearchParams([...q, ['group_by', k]])}`))),
        canSeeRecords ? api.get<SessionRecords>(`/stats/sessions?${recordQuery}`) : Promise.resolve(null),
      ]);
      if (mine !== seq) return;
      groups = Object.fromEntries(keys.map((k, i) => [k, summaries[i]]));
      records = r?.records ?? [];
      cursor = r?.next_cursor ?? null;
      loaded = true;
      const answered = summaries[0].time_zone;
      if (answered && answered !== zone) {
        const before = zone ?? undefined;
        zone = answered;
        // The first answer tells the server's zone; a preset chosen before that follows it.
        rezone(before, answered);
      }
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
    void [from, to, bucket, detailKey, stream, protocol, user, client, canSeeRecords];
    clearTimeout(timer);
    timer = setTimeout(() => void refresh(), 250);
    return () => clearTimeout(timer);
  });

  function toggleDim(dim: Dim) {
    groupBy = groupBy.includes(dim) ? groupBy.filter((d) => d !== dim) : DIMS.map((d) => d.key).filter((k) => k === dim || groupBy.includes(k));
    detailAll = false;
  }

  /** "Show all" of a ranked list: the detailed table grouped by that one thing. */
  function showAll(dim: Dim) {
    groupBy = [dim];
    detailAll = true;
    detailSearch = '';
    sortKey = 'sessions';
    sortDir = -1;
    queueMicrotask(() => detailEl?.scrollIntoView({ behavior: 'smooth', block: 'start' }));
  }
  let detailEl = $state<HTMLElement>();

  function clearFilters() {
    stream = '';
    protocol = '';
    user = '';
    client = '';
  }
  const filtering = $derived(stream !== '' || protocol !== '' || user.trim() !== '' || client.trim() !== '');
  const activeFilters = $derived((stream !== '' ? 1 : 0) + (protocol !== '' ? 1 : 0) + (user.trim() !== '' ? 1 : 0) + (client.trim() !== '' ? 1 : 0));

  // The Filters popover: closes on a click elsewhere and on Escape.
  let filtersOpen = $state(false);
  let filtersEl = $state<HTMLDivElement>();
  function away(e: PointerEvent) {
    if (filtersOpen && filtersEl && !filtersEl.contains(e.target as Node)) filtersOpen = false;
  }

  // ---- naming ------------------------------------------------------------------------------

  function keyOf(row: SummaryRow, dim: Dim): string {
    return (row[dim] ?? '') as string;
  }

  /** What a group key shows: stream names with their id, "(none)" for an empty key. */
  function keyText(dim: Dim, value: string): string {
    if (dim === 'stream') return names[value] && names[value] !== value ? `${names[value]} (${value})` : value;
    if (dim === 'protocol') return protocolName(value);
    if (dim === 'client') return value === '' ? '(not listed)' : value;
    if (dim === 'country') return value === '' ? '(unknown)' : `${countryLabel(value)} ${countryName(value)}`;
    return value === '' ? '(none)' : value;
  }

  // ---- key figures -------------------------------------------------------------------------

  const main = $derived(groups[bucket] ?? null);
  const totals = $derived(main?.totals ?? null);

  /** A text such as "3 h 12 min" or "12.3 MB" as a number and a small unit, like the other figures. */
  function split(text: string): { value: string; unit?: string } {
    const m = /^(\S+) (\S+)$/.exec(text);
    return m ? { value: m[1], unit: m[2] } : { value: text };
  }

  /** A watch time as one number and one unit, so a big total still fits a figure ("15.2 h"). */
  function watchParts(seconds: number): { value: string; unit?: string } {
    const one = (n: number) => String(Math.round(n * 10) / 10);
    if (seconds < 60) return { value: String(Math.floor(seconds)), unit: 's' };
    if (seconds < 3600) return { value: String(Math.floor(seconds / 60)), unit: 'min' };
    if (seconds < 48 * 3600) return { value: one(seconds / 3600), unit: 'h' };
    return { value: one(seconds / 86400), unit: 'd' };
  }

  const clientCount = $derived((groups.client?.rows ?? []).filter((r) => r.client).length);

  const figures = $derived.by<Figure[]>(() => {
    const t = totals;
    if (!t) return [];
    const watch = watchParts(t.watch_seconds);
    const sent = split(bytes(t.bytes));
    const rate = t.avg_bitrate_bps > 0 ? bitrateParts(t.avg_bitrate_bps) : null;
    const per = bucket === 'day' ? 'day' : 'hour';
    return [
      {
        key: 'sessions',
        label: 'Sessions',
        value: int(t.sessions),
        spark: { values: series.sessions, label: `Sessions per ${per}` },
        sub: `${int(t.streams)} ${t.streams === 1 ? 'stream' : 'streams'} watched`,
      },
      {
        key: 'viewers',
        label: 'Viewers',
        value: int(t.unique_users),
        sub: t.unique_users === 0 ? 'No user names in these sessions' : clientCount > 0 ? `${int(clientCount)} known ${clientCount === 1 ? 'client' : 'clients'}` : 'Distinct users and tokens',
      },
      {
        key: 'watch',
        label: 'Watch time',
        value: watch.value,
        unit: watch.unit,
        spark: { values: series.watch, label: `Watch time per ${per}` },
        sub: `${duration(t.watch_seconds)} · ${duration(t.avg_watch_seconds)} per session`,
      },
      {
        key: 'sent',
        label: 'Data sent',
        value: sent.value,
        unit: sent.unit,
        sub: 'Delivered to viewers',
      },
      {
        key: 'peak',
        label: 'Peak concurrent',
        value: int(t.peak_concurrent),
        spark: { values: series.peak, label: `Peak viewers per ${per}`, color: 'var(--series-2)' },
        sub: t.peak_concurrent === 1 ? 'Viewer at the same time' : 'Viewers at the same time',
      },
      {
        key: 'rate',
        label: 'Average bit rate',
        value: rate ? rate.value : '–',
        unit: rate?.unit,
        sub: 'Per session, while watching',
      },
    ];
  });

  // ---- chart -------------------------------------------------------------------------------

  /** The slots of the chart: days of the range, or hours counted from the start of the range. */
  const slots = $derived.by<number[]>(() => {
    if (!rangeOk) return [];
    if (hourly) {
      const start = Date.parse(main?.from ?? '');
      const end = Math.min(Date.parse(main?.to ?? ''), Date.now());
      if (Number.isNaN(start) || Number.isNaN(end)) return [];
      const out: number[] = [];
      for (let t = start; t < end; t += HOUR) out.push(t);
      return out;
    }
    let first = dayMs(from);
    const last = dayMs(to);
    if (last - first < DAY) first = last - DAY;
    const out: number[] = [];
    for (let t = first; t <= last; t += DAY) out.push(t);
    return out;
  });

  const series = $derived.by(() => {
    const byKey = new Map<number, SummaryRow>();
    for (const r of main?.rows ?? []) {
      const t = hourly ? Date.parse(r.hour ?? '') : dayMs(r.day ?? '');
      if (!Number.isNaN(t)) byKey.set(t, r);
    }
    const pick = (f: (r: SummaryRow) => number) => slots.map((t) => (byKey.has(t) ? f(byKey.get(t)!) : 0));
    return {
      sessions: pick((r) => r.sessions),
      peak: pick((r) => r.peak_concurrent),
      watch: pick((r) => Math.round(r.watch_seconds / 60)),
    };
  });

  const chart = $derived.by(() => {
    const color = 'var(--accent)';
    const list: ChartSeries[] =
      metric === 'sessions'
        ? [{ key: 'sessions', label: 'Sessions', color, values: series.sessions, area: true, format: (v) => int(v) }]
        : metric === 'peak'
          ? [{ key: 'peak', label: 'Peak viewers', color, values: series.peak, area: true, format: (v) => int(v) }]
          : [{ key: 'watch', label: 'Watch time', color, values: series.watch, area: true, format: (v) => duration(v * 60) }];
    const step = hourly ? (slots.length > 30 ? 6 * HOUR : 3 * HOUR) : Math.max(1, Math.ceil(slots.length / 8)) * DAY;
    return { list, step };
  });

  const zoneFormats = $derived.by(() => {
    const timeZone = zone ?? undefined;
    const make = (o: Intl.DateTimeFormatOptions) => {
      try {
        return new Intl.DateTimeFormat('en-GB', { ...o, timeZone, hourCycle: 'h23' });
      } catch {
        return new Intl.DateTimeFormat('en-GB', { ...o, hourCycle: 'h23' });
      }
    };
    return {
      hour: make({ hour: '2-digit', minute: '2-digit' }),
      dayHour: make({ weekday: 'short', hour: '2-digit', minute: '2-digit' }),
      stamp: make({ day: '2-digit', month: 'short', hour: '2-digit', minute: '2-digit' }),
    };
  });
  const chartLabel = (ms: number) =>
    hourly ? (slots.length > 26 ? zoneFormats.dayHour : zoneFormats.hour).format(new Date(ms)) : dayLabel.format(new Date(ms));
  const stamp = (ms: number) => zoneFormats.stamp.format(new Date(ms));

  // ---- ranked lists ------------------------------------------------------------------------

  function ranked(dim: Dim, label: (value: string) => string, mutedEmpty: boolean): RankRow[] {
    const rows = groups[dim]?.rows ?? [];
    return rows
      .slice()
      .sort((a, b) => b.sessions - a.sessions)
      .map((r) => {
        const value = keyOf(r, dim);
        return { key: value || '(none)', label: label(value), value: r.sessions, text: int(r.sessions), muted: mutedEmpty && value === '' };
      });
  }
  /** A stream name two streams share is told apart by its id. */
  const streamLabel = (v: string) => {
    const n = names[v] || v;
    return n !== v && Object.values(names).filter((x) => x === n).length > 1 ? `${n} (${v})` : n;
  };
  const topStreams = $derived(ranked('stream', streamLabel, false));
  const topClients = $derived(ranked('client', (v) => (v === '' ? 'Not a listed client' : v), true));
  const topCountries = $derived(ranked('country', (v) => (v === '' ? 'Unknown country' : `${countryLabel(v)} ${countryName(v)}`), true));
  const topProtocols = $derived(ranked('protocol', (v) => protocolName(v), false));

  // ---- detailed table ----------------------------------------------------------------------

  type SortKey = Dim | 'sessions' | 'unique_users' | 'streams' | 'watch_seconds' | 'avg_watch_seconds' | 'bytes' | 'avg_bitrate_bps' | 'peak_concurrent';
  let sortKey = $state<SortKey | null>(null);
  let sortDir = $state<1 | -1>(1);

  const detail = $derived(detailKey ? (groups[detailKey] ?? null) : null);
  const allRows = $derived.by(() => {
    let list = detail?.rows ?? [];
    const q = detailSearch.trim().toLowerCase();
    if (q) list = list.filter((r) => groupBy.some((d) => keyText(d, keyOf(r, d)).toLowerCase().includes(q)));
    if (!sortKey) return list;
    const key = sortKey;
    const dir = sortDir;
    return list.slice().sort((a, b) => {
      const isDim = DIMS.some((d) => d.key === key);
      const x = (isDim ? keyOf(a, key as Dim) : a[key as keyof SummaryRow]) as string | number;
      const y = (isDim ? keyOf(b, key as Dim) : b[key as keyof SummaryRow]) as string | number;
      if (typeof x === 'number' && typeof y === 'number') return (x - y) * dir;
      return String(x).localeCompare(String(y)) * dir;
    });
  });
  const rows = $derived(detailAll ? allRows : allRows.slice(0, DETAIL_ROWS));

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

  const streamOptions = $derived(live.streams.map((s) => ({ id: s.id, name: s.name })));
  const ended = (r: SessionRecord) => Date.parse(r.ended_at);
  const zoneNote = $derived(zone ? `${hourly ? 'Hours' : 'Days'} in ${zone} (server time)` : '');
  const empty = $derived(loaded && !loading && rangeOk && totals !== null && totals.sessions === 0);
</script>

<svelte:window onpointerdown={away} />

<div class="stats" class:loading>
  <div class="bar">
    <DateRange bind:from bind:to timeZone={zone ?? undefined} />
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
    {#if filtering}<button type="button" class="btn ghost small" onclick={clearFilters}>Clear</button>{/if}
    <span class="sp"></span>
    {#if zoneNote}<span class="t-small tz">{zoneNote}</span>{/if}
    {#if canSeeRecords}
      <button type="button" class="btn ghost" onclick={download} disabled={downloading || !rangeOk}>
        <Icon name="download" size={16} /> {downloading ? 'Preparing…' : 'Download CSV'}
      </button>
    {/if}
  </div>

  {#if !rangeOk}
    <p class="note">Pick a start date that is not after the end date.</p>
  {:else if failure}
    <p class="note bad" role="alert">Could not load the statistics. {failure}</p>
  {/if}

  {#if recordsOff && loaded && totals?.sessions === 0}
    <EmptyState art="sessions" title="Session records are switched off." text="Nothing is recorded, so there is nothing to show here. Turn them on to see who watches what.">
      <a class="btn primary" href="#/settings/storage">Open the session record settings</a>
    </EmptyState>
  {:else if empty}
    <EmptyState
      art="sessions"
      title="No sessions in this range."
      text={filtering
        ? 'Try another range or clear the filters.'
        : `A session is recorded when it ends${sessionsConfig?.retention_days ? `, and kept for ${sessionsConfig.retention_days} days` : ''}. Try a longer range.`}
    >
      {#if filtering}<button type="button" class="btn" onclick={clearFilters}>Clear filters</button>
      {:else}<a class="btn" href="#/settings/storage">Session record settings</a>{/if}
    </EmptyState>
  {:else if !loaded}
    {#if !failure}<p class="note" aria-busy="true">Loading the statistics.</p>{/if}
  {:else}
    {#if totals}
      <StatStrip {figures} label="Totals for the selected range" />
    {/if}

    <section class="block" aria-label={hourly ? 'Per hour' : 'Per day'}>
      <div class="bhead">
        <h2>{hourly ? 'Per hour' : 'Per day'}</h2>
        <div class="seg" role="group" aria-label="Chart metric">
          <button type="button" aria-pressed={metric === 'sessions'} onclick={() => (metric = 'sessions')}>Sessions</button>
          <button type="button" aria-pressed={metric === 'peak'} onclick={() => (metric = 'peak')}>Peak viewers</button>
          <button type="button" aria-pressed={metric === 'watch'} onclick={() => (metric = 'watch')}>Watch time</button>
        </div>
      </div>
      <Chart
        times={slots}
        series={chart.list}
        domain={[slots[0] ?? 0, slots[slots.length - 1] ?? 1]}
        height={210}
        xStep={chart.step}
        xAnchor={hourly ? (slots[0] ?? 0) : 0}
        xLabel={chartLabel}
        empty="No sessions in this range."
        label={hourly ? 'Sessions per hour' : 'Sessions per day'}
      />
    </section>

    <div class="ranks">
      <RankedList title="Top streams" sub="sessions" rows={topStreams} onall={() => showAll('stream')} />
      <RankedList title="Top clients" sub="sessions" rows={topClients} onall={() => showAll('client')} />
      <RankedList title="Countries" sub="sessions" rows={topCountries} onall={() => showAll('country')}>
        {#if topCountries.length > 0}<GeoAttribution />{/if}
      </RankedList>
      <RankedList title="Protocols" sub="sessions" rows={topProtocols} onall={() => showAll('protocol')} />
    </div>

    <section class="block" aria-label="Details" bind:this={detailEl}>
      <div class="bhead">
        <h2>Details</h2>
        <div class="seg" role="group" aria-label="Group by">
          {#each DIMS as dim (dim.key)}
            <button type="button" aria-pressed={groupBy.includes(dim.key)} onclick={() => toggleDim(dim.key)}>{dim.label}</button>
          {/each}
        </div>
        <input class="field search" type="search" bind:value={detailSearch} placeholder="Search the rows" aria-label="Search the rows" />
      </div>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="scroll" role="region" aria-label="Summary" tabindex="0">
        <table class="rl dense">
          <thead>
            <tr>
              {#each groupBy as dim (dim)}
                <th class="dim" aria-sort={ariaSort(dim)}>
                  <button type="button" class="sorter" onclick={() => sortBy(dim)}>
                    {DIMS.find((d) => d.key === dim)?.label}<span class="dir" aria-hidden="true">{arrow(dim)}</span>
                  </button>
                </th>
              {/each}
              {#each METRICS as m (m.key)}
                <th class="r" aria-sort={ariaSort(m.key)}>
                  <button type="button" class="sorter" onclick={() => sortBy(m.key)}>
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
                  <td class="dim"><span class="rl-name-plain">{keyText(dim, keyOf(row, dim))}</span></td>
                {/each}
                {#each METRICS as m (m.key)}
                  <td class="r num">{metricText(m.key, row)}</td>
                {/each}
              </tr>
            {:else}
              <tr>
                <td colspan={groupBy.length + METRICS.length} class="empty">
                  {#if loading}Loading…{:else if groupBy.length === 0}Pick what to group by to see rows. The figures above cover everything selected.{:else if detailSearch.trim()}No rows match the search.{:else}No sessions in this range.{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if allRows.length > DETAIL_ROWS}
        <div class="more">
          <button type="button" class="btn" onclick={() => (detailAll = !detailAll)}>
            {detailAll ? 'Show fewer' : `Show all ${int(allRows.length)} rows`}
          </button>
        </div>
      {/if}
      {#if detail?.truncated}
        <p class="note">There are more groups than are shown. Narrow the range or the grouping.</p>
      {/if}
      {#if groupBy.includes('country') || records.some((r) => r.country)}<GeoAttribution />{/if}
    </section>

    {#if canSeeRecords}
      <section class="block" aria-label="Sessions">
        <div class="bhead"><h2>Sessions</h2><span class="t-small">Newest first. Addresses and players are only shown to operators and administrators.</span></div>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="scroll" role="region" aria-label="Session list" tabindex="0">
          <table class="tbl">
            <thead>
              <tr>
                <th>Ended</th><th>Stream</th><th>Protocol</th><th>Client</th><th>User</th><th>Viewer</th><th>IP address</th><th>Country</th><th>Player</th>
                <th class="r">Duration</th><th class="r">Data</th><th>Reason</th>
              </tr>
            </thead>
            <tbody>
              {#each records as r (r.id)}
                <tr>
                  <td class="num" title={r.ended_at}>{stamp(ended(r))}</td>
                  <td>{r.stream_name || r.stream}<div class="mono muted">{r.stream}{r.rendition ? ` · ${r.rendition}` : ''}</div></td>
                  <td><span class="tag kind">{protocolName(r.protocol)}</span></td>
                  <td>{r.client ?? (r.client_claimed ? '' : '-')}{#if r.client_claimed && r.client_claimed !== r.client}<div class="muted" title="The name the client gave itself; it is not checked">{r.client_claimed} (claimed)</div>{/if}</td>
                  <td>{r.user ?? '-'}</td>
                  <td class="mono">{r.viewer ?? '-'}</td>
                  <td class="mono">{r.ip ?? '-'}</td>
                  <td title={r.country ? countryName(r.country) : ''}>{r.country ? countryLabel(r.country) : '-'}</td>
                  <td class="ua muted" title={r.user_agent ?? ''}>{r.user_agent ?? r.client_app ?? '-'}</td>
                  <td class="r num">{duration(r.duration_s)}</td>
                  <td class="r num">{bytes(r.bytes)}</td>
                  <td>{REASONS[r.end_reason] ?? r.end_reason}</td>
                </tr>
              {:else}
                <tr><td colspan="12" class="empty">{loading ? 'Loading…' : 'No sessions in this range.'}</td></tr>
              {/each}
            </tbody>
          </table>
        </div>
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
    gap: var(--s-6);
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
    color: var(--ink-2);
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
  .bhead {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2) var(--s-4);
    margin-bottom: var(--s-3);
  }
  .bhead h2 {
    margin: 0;
  }
  .bhead .seg,
  .bhead .t-small {
    margin-left: auto;
  }
  .bhead .seg ~ .search {
    margin-left: 0;
  }
  .search {
    width: 220px;
    max-width: 100%;
  }
  .ranks {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
    gap: var(--s-6) var(--s-7);
  }
  .scroll {
    overflow-x: auto;
  }
  /* The detailed table is the row-list look at a calmer height: it has many rows of numbers. */
  .rl.dense {
    min-width: 960px;
  }
  .rl.dense th,
  .rl.dense td {
    padding-top: 11px;
    padding-bottom: 11px;
    vertical-align: middle;
  }
  .rl.dense th.dim,
  .rl.dense td.dim {
    width: 20%;
  }
  .rl.dense th.r,
  .rl.dense td.r {
    text-align: right;
  }
  .rl-name-plain {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .sorter {
    all: unset;
    cursor: pointer;
    font: inherit;
    color: inherit;
  }
  .sorter:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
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
