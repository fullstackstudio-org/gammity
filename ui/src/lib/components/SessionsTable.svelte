<script lang="ts">
  // The live list of client sessions. It reads `live.sessions`, which the server pushes over the
  // WebSocket (a snapshot, then changes once a second), so nothing here polls. With `streamId` the
  // list shows only that stream's sessions (the stream page); without it, all of them with a
  // stream filter and an optional grouping by stream.
  import type { SessionInfo } from '../api-types';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { bitrate, bytes, dateTime, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let { streamId = null }: { streamId?: string | null } = $props();

  let search = $state('');
  let streamFilter = $state('');
  let protocolFilter = $state('');
  let grouped = $state(false);

  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT' };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;

  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);
  const scoped = $derived(streamId ? live.sessions.filter((s) => s.stream === streamId) : live.sessions);

  /** Sessions per stream and per protocol within the scope, for the filters. */
  const streamCounts = $derived(countBy(scoped, (s) => s.stream));
  const protocolCounts = $derived(countBy(scoped, (s) => s.protocol));

  function countBy(list: SessionInfo[], key: (s: SessionInfo) => string): [string, number][] {
    const counts = new Map<string, number>();
    for (const s of list) counts.set(key(s), (counts.get(key(s)) ?? 0) + 1);
    return [...counts.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  }

  function matches(s: SessionInfo, q: string): boolean {
    if (!q) return true;
    return [
      s.stream,
      names[s.stream] ?? '',
      s.output,
      protocolName(s.protocol),
      s.ip ?? s.remote ?? '',
      s.user_agent ?? '',
      s.peer_info ?? '',
      s.user ?? '',
    ]
      .join(' ')
      .toLowerCase()
      .includes(q);
  }

  const visible = $derived.by(() => {
    const q = search.trim().toLowerCase();
    return scoped.filter(
      (s) =>
        (!streamFilter || s.stream === streamFilter) &&
        (!protocolFilter || s.protocol === protocolFilter) &&
        matches(s, q),
    );
  });

  /** The rows in display order; a group header precedes each stream when grouping is on. */
  const rows = $derived.by(() => {
    if (!grouped || streamId) return visible.map((s) => ({ kind: 'session' as const, s }));
    const byStream = new Map<string, SessionInfo[]>();
    for (const s of visible) byStream.set(s.stream, [...(byStream.get(s.stream) ?? []), s]);
    const out: ({ kind: 'group'; stream: string; list: SessionInfo[] } | { kind: 'session'; s: SessionInfo })[] = [];
    for (const [stream, list] of [...byStream.entries()].sort((a, b) =>
      (names[a[0]] ?? a[0]).localeCompare(names[b[0]] ?? b[0]),
    )) {
      out.push({ kind: 'group', stream, list });
      for (const s of list) out.push({ kind: 'session', s });
    }
    return out;
  });

  const totalBytes = $derived(visible.reduce((sum, s) => sum + s.bytes_sent, 0));
  const totalRate = $derived(visible.reduce((sum, s) => sum + s.bitrate_bps, 0));
  const filtering = $derived(search.trim() !== '' || streamFilter !== '' || protocolFilter !== '');
  const columns = $derived(streamId ? 9 : 10);

  /** How long a session has been open, counted up in the browser between server updates. */
  function age(s: SessionInfo): number {
    return (live.now + live.clockOffsetMs - s.started_at_ms) / 1000;
  }

  function clear() {
    search = '';
    streamFilter = '';
    protocolFilter = '';
  }

  async function close(s: SessionInfo) {
    try {
      await api.delete(`/sessions/${s.id}`);
      live.removeSession(s.id);
      toasts.show('ok', 'Session closed');
    } catch (e) {
      toasts.show('bad', `Could not close the session. ${errorText(e)}`);
    }
  }

  function queryText(s: SessionInfo): string {
    return (s.query ?? []).map((p) => (p.value ? `${p.key}=${p.value}` : p.key)).join('&');
  }
</script>

<div class="sessions" class:stale={live.stale}>
  <div class="bar">
    <label class="search">
      <span class="sr-only">Search sessions</span>
      <input
        type="search"
        bind:value={search}
        placeholder={streamId ? 'Search by IP, player or user' : 'Search by stream, IP, player or user'}
        class="field"
      />
    </label>

    {#if !streamId}
      <label class="pick">
        <span class="t-label">Stream</span>
        <select class="field" bind:value={streamFilter}>
          <option value="">All streams</option>
          {#each streamCounts as [id, n] (id)}
            <option value={id}>{names[id] ?? id} ({n})</option>
          {/each}
        </select>
      </label>
    {/if}

    <div class="chips" role="group" aria-label="Filter by protocol">
      <button type="button" class="chip" aria-pressed={protocolFilter === ''} onclick={() => (protocolFilter = '')}>
        All <span class="n num">{scoped.length}</span>
      </button>
      {#each protocolCounts as [p, n] (p)}
        <button
          type="button"
          class="chip"
          aria-pressed={protocolFilter === p}
          onclick={() => (protocolFilter = protocolFilter === p ? '' : p)}
        >
          {protocolName(p)} <span class="n num">{n}</span>
        </button>
      {/each}
    </div>

    {#if !streamId}
      <label class="toggle">
        <input type="checkbox" bind:checked={grouped} />
        Group by stream
      </label>
    {/if}

    <div class="sums">
      <span class="t-label">Showing <strong class="num ink">{int(visible.length)}</strong></span>
      <span class="t-label">Rate <strong class="num ink">{bitrate(totalRate)}</strong></span>
      <span class="t-label">Sent <strong class="num ink">{bytes(totalBytes)}</strong></span>
    </div>
  </div>

  <div class="panel scroll">
    <table class="tbl">
      <thead>
        <tr>
          {#if !streamId}<th>Stream</th>{/if}
          <th>Protocol</th><th>IP address</th><th>Player</th><th>User</th><th>Output</th>
          <th class="r">Duration</th><th class="r">Sent</th><th class="r">Rate</th><th class="r">Action</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as row (row.kind === 'group' ? `g:${row.stream}` : row.s.id)}
          {#if row.kind === 'group'}
            <tr class="grp">
              <td colspan={columns}>
                <a href={streamHref(row.stream)} class="sname">{names[row.stream] ?? row.stream}</a>
                <span class="t-small">
                  {row.list.length === 1 ? '1 session' : `${row.list.length} sessions`},
                  {bitrate(row.list.reduce((sum, x) => sum + x.bitrate_bps, 0))}
                </span>
              </td>
            </tr>
          {:else}
            {@const s = row.s}
            <tr>
              {#if !streamId}
                <td>
                  <a href={streamHref(s.stream)} class="sname">{names[s.stream] ?? s.stream}</a>
                  <div class="mono muted">{s.stream}</div>
                </td>
              {/if}
              <td><span class="tag kind">{protocolName(s.protocol)}</span></td>
              <td class="mono" title={queryText(s) ? `Request parameters: ${queryText(s)}` : ''}>{s.ip ?? s.remote ?? '-'}</td>
              <td class="ua muted" title={s.user_agent ?? s.peer_info ?? ''}>{s.user_agent ?? s.peer_info ?? '-'}</td>
              <td>{s.user ?? '-'}</td>
              <td class="mono">{s.output}</td>
              <td class="r num" title={dateTime(s.started_at_ms)}>{duration(age(s))}</td>
              <td class="r num">{bytes(s.bytes_sent)}</td>
              <td class="r num">{s.bitrate_bps > 0 ? bitrate(s.bitrate_bps) : '-'}</td>
              <td class="r">
                {#if auth.canOperate}
                  <ConfirmButton
                    label="Close session"
                    confirmText="Close this session?"
                    danger
                    small
                    onconfirm={() => close(s)}
                  />
                {/if}
              </td>
            </tr>
          {/if}
        {:else}
          <tr>
            <td colspan={columns} class="empty">
              {#if !live.sessionsLoaded}
                Waiting for the server.
              {:else if filtering && scoped.length > 0}
                No session matches these filters. <button type="button" class="link" onclick={clear}>Clear filters</button>
              {:else if streamId}
                No one is watching this stream right now.
              {:else}
                No active sessions. Viewers show up here as soon as they start watching.
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</div>

<style>
  .sessions {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .sessions.stale {
    opacity: 0.8;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 12px;
  }
  .search {
    flex: 0 1 22rem;
  }
  .search .field {
    width: 100%;
  }
  .pick {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 14px;
  }
  .sums {
    display: flex;
    gap: 20px;
    margin-left: auto;
  }
  .ink {
    color: var(--ink);
    margin-left: 4px;
  }
  .scroll {
    overflow-x: auto;
  }
  .sname {
    font-weight: 600;
    text-decoration: none;
  }
  .sname:hover {
    color: var(--accent);
    text-decoration: underline;
  }
  .muted {
    color: var(--muted);
  }
  .ua {
    max-width: 22rem;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
  }
  .grp td {
    background: var(--surface-2);
    padding-top: 6px;
    padding-bottom: 6px;
  }
  .empty {
    padding: 36px 16px !important;
    text-align: center;
    color: var(--muted);
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
    text-decoration: underline;
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
</style>
