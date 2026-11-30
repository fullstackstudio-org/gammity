<script lang="ts">
  // The live list of client sessions. It reads `live.sessions`, which the server pushes over the
  // WebSocket (a snapshot, then changes once a second), so nothing here polls. With `streamId` the
  // list shows only that stream's sessions (the stream page); without it, all of them with a
  // stream filter and an optional grouping by stream.
  import type { BulkSessionsResult, SessionInfo } from '../api-types';
  import { countOf, Runner } from '../bulk.svelte';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import { Selection } from '../selection.svelte';
  import BulkBar from './BulkBar.svelte';
  import SelectCheck from './SelectCheck.svelte';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { bitrate, bytes, countryName, dateTime, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let { streamId = null }: { streamId?: string | null } = $props();

  let search = $state('');
  let streamFilter = $state('');
  let protocolFilter = $state('');
  let userFilter = $state<string | undefined>(undefined);
  let grouped = $state(false);

  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', icecast: 'Radio' };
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
      s.country ?? '',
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
        (!userFilter || s.user === userFilter) &&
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
  const filtering = $derived(search.trim() !== '' || streamFilter !== '' || protocolFilter !== '' || !!userFilter);
  const columns = $derived((streamId ? 11 : 12) + (auth.canOperate ? 1 : 0));

  const streamChoices = $derived(streamCounts.map(([id, n]) => ({ value: id, detail: `${names[id] ?? id}, ${countOf(n, 'session')}` })));
  const userChoices = $derived(
    countBy(scoped.filter((s) => s.user), (s) => s.user ?? '').map(([user, n]) => ({ value: user, detail: countOf(n, 'session') })),
  );

  // ---- bulk: disconnect what is ticked ------------------------------------------------------
  const sel = new Selection();
  const runner = new Runner();
  /** The listed sessions: what "select all" ticks, so the filters decide (all sessions of a user, of an IP). */
  const order = $derived(visible.map((s) => String(s.id)));
  $effect(() => sel.prune(live.sessions.map((s) => String(s.id))));

  async function disconnectSelected() {
    const ids = [...sel.ids];
    runner.running = true;
    runner.label = 'Disconnecting';
    runner.total = ids.length;
    runner.done = 0;
    try {
      const result = await api.post<BulkSessionsResult>('/bulk/sessions', { action: 'disconnect', ids });
      for (const r of result.results) if (r.ok) live.removeSession(Number(r.id));
      runner.results = result.results.map((r) => ({ id: r.id, ok: r.ok, error: r.error?.message }));
      sel.ids = new Set(result.results.filter((r) => !r.ok).map((r) => r.id));
      if (result.done > 0) toasts.show(result.failed === 0 ? 'ok' : 'warn', `${countOf(result.done, 'session')} disconnected.`);
    } catch (e) {
      toasts.show('bad', `Could not disconnect the sessions. ${errorText(e)}`);
    } finally {
      runner.running = false;
    }
  }

  /** How long a session has been open, counted up in the browser between server updates. */
  function age(s: SessionInfo): number {
    return (live.now + live.clockOffsetMs - s.started_at_ms) / 1000;
  }

  function clear() {
    search = '';
    streamFilter = '';
    protocolFilter = '';
    userFilter = undefined;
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

  const hasToken = (s: SessionInfo) => (s.query ?? []).some((p) => /token|key|auth/i.test(p.key));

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
        placeholder={streamId ? 'Search by IP, country, player or user' : 'Search by stream, IP, country, player or user'}
        class="field"
      />
    </label>

    {#if !streamId}
      <label class="pick">
        <span class="t-label">Stream</span>
        <span class="pickbox">
          <SearchableSelect
            id="sessions-stream"
            label="Stream"
            options={streamChoices}
            bind:value={() => streamFilter || undefined, (v) => (streamFilter = v ?? '')}
            clearable
            noneLabel="All streams"
            placeholder="All streams"
            mono
          />
        </span>
      </label>
    {/if}
    <label class="pick">
      <span class="t-label">User</span>
      <span class="pickbox">
        <SearchableSelect id="sessions-user" label="User" options={userChoices} bind:value={userFilter} clearable noneLabel="All users" placeholder="All users" />
      </span>
    </label>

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

  {#if auth.canOperate}
    <BulkBar selection={sel} noun="session" {order} {runner}>
      <ConfirmButton
        label="Disconnect {countOf(sel.count, 'session')}"
        confirmText="Disconnect {countOf(sel.count, 'session')}?"
        danger
        small
        busy={runner.running}
        onconfirm={disconnectSelected}
      />
    </BulkBar>
  {/if}

  <div class="panel scroll">
    <table class="tbl">
      <thead>
        <tr>
          {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed sessions" /></th>{/if}
          {#if !streamId}<th>Stream</th>{/if}
          <th>Protocol</th><th>Address</th><th>Country</th><th class="r">Transmitted</th><th class="r">Rate</th><th class="r">Duration</th>
          <th>Token</th><th>User</th><th>User agent</th><th>Output</th><th class="r">Action</th>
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
              {#if auth.canOperate}
                <td class="chk"><SelectCheck selection={sel} {order} id={String(s.id)} label="Select session {s.id}" /></td>
              {/if}
              {#if !streamId}
                <td>
                  <a href={streamHref(s.stream)} class="sname">{names[s.stream] ?? s.stream}</a>
                  <div class="mono muted">{s.stream}</div>
                </td>
              {/if}
              <td><span class="tag kind">{protocolName(s.protocol)}</span></td>
              <td class="mono" title={queryText(s) ? `Request parameters: ${queryText(s)}` : ''}>{s.ip ?? s.remote ?? '-'}</td>
              <td class="mono" title={s.country ? countryName(s.country) : 'Unknown country'}>{s.country ?? '-'}</td>
              <td class="r num">{bytes(s.bytes_sent)}</td>
              <td class="r num">{s.bitrate_bps > 0 ? bitrate(s.bitrate_bps) : '-'}</td>
              <td class="r num" title={dateTime(s.started_at_ms)}>{duration(age(s))}</td>
              <td title="The request carried a token (its value is never shown)">{hasToken(s) ? 'token' : '-'}</td>
              <td>{s.user ?? '-'}</td>
              <td class="ua muted" title={s.user_agent ?? s.peer_info ?? ''}>{s.user_agent ?? s.peer_info ?? '-'}</td>
              <td class="mono">{s.output}</td>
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
  .pickbox {
    display: inline-block;
    min-width: 200px;
  }
  .tbl th.chk,
  .tbl td.chk {
    width: 40px;
  }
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
