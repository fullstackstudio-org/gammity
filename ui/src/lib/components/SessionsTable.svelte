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
  import { clientCounts, clientLabel, isClient } from '../clients';
  import { bitrate, bytes, dateTime, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EmptyState from './EmptyState.svelte';
  import Toolbar from './Toolbar.svelte';

  let { streamId = null }: { streamId?: string | null } = $props();

  let search = $state('');
  let streamFilter = $state('');
  let protocolFilter = $state('');
  let userFilter = $state<string | undefined>(undefined);
  let clientFilter = $state<string | undefined>(undefined);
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
      s.user_agent ?? '',
      s.peer_info ?? '',
      s.client_app ?? '',
      s.user ?? '',
      s.client ?? '',
      s.client_claimed ?? '',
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
        (!clientFilter || isClient(s, clientFilter)) &&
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
  const filtering = $derived(search.trim() !== '' || streamFilter !== '' || protocolFilter !== '' || !!userFilter || !!clientFilter);
  const activeFilters = $derived((streamFilter !== '' ? 1 : 0) + (protocolFilter !== '' ? 1 : 0) + (userFilter ? 1 : 0) + (clientFilter ? 1 : 0));
  const columns = $derived((streamId ? 9 : 10) + (auth.canOperate ? 1 : 0));

  const streamChoices = $derived(streamCounts.map(([id, n]) => ({ value: id, detail: `${names[id] ?? id}, ${countOf(n, 'session')}` })));
  const userChoices = $derived(
    countBy(scoped.filter((s) => s.user), (s) => s.user ?? '').map(([user, n]) => ({ value: user, detail: countOf(n, 'session') })),
  );

  /** The client names (known clients, and names clients claim) that have sessions in this scope, for the filter. */
  const clientChoices = $derived(clientCounts(scoped).map(([name, n]) => ({ value: name, detail: countOf(n, 'session') })));
  // A client that has no sessions any more cannot be filtered on: the filter lets go of it.
  $effect(() => {
    if (clientFilter && !clientChoices.some((c) => c.value === clientFilter)) clientFilter = undefined;
  });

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
    clientFilter = undefined;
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
  <Toolbar
    bind:query={search}
    placeholder={streamId ? 'Search client, IP, player or user' : 'Search stream, client, IP, player or user'}
    searchLabel="Search sessions"
    {activeFilters}
  >
    {#snippet filters()}
      {#if !streamId}
        <div class="f">
          <span class="t-label">Stream</span>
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
        </div>
      {/if}
      {#if clientChoices.length > 0}
        <div class="f">
          <span class="t-label">Client</span>
          <SearchableSelect id="sessions-client" label="Client" options={clientChoices} bind:value={clientFilter} clearable noneLabel="All clients" placeholder="All clients" />
        </div>
      {/if}
      <div class="f">
        <span class="t-label">User</span>
        <SearchableSelect id="sessions-user" label="User" options={userChoices} bind:value={userFilter} clearable noneLabel="All users" placeholder="All users" />
      </div>
      <label class="f">
        <span class="t-label">Protocol</span>
        <select class="field" bind:value={protocolFilter} aria-label="Protocol">
          <option value="">All protocols ({scoped.length})</option>
          {#each protocolCounts as [p, n] (p)}<option value={p}>{protocolName(p)} ({n})</option>{/each}
        </select>
      </label>
      {#if activeFilters > 0}<button type="button" class="btn small" onclick={clear}>Clear filters</button>{/if}
    {/snippet}
    {#snippet trailing()}
      {#if !streamId}
        <div class="seg" role="group" aria-label="Layout">
          <button type="button" aria-pressed={!grouped} onclick={() => (grouped = false)}>All sessions</button>
          <button type="button" aria-pressed={grouped} onclick={() => (grouped = true)}>By stream</button>
        </div>
      {/if}
    {/snippet}
  </Toolbar>

  <p class="sums num" aria-live="polite">
    <strong>{int(visible.length)}</strong>
    {visible.length === 1 ? 'session' : 'sessions'}{visible.length > 0 ? `, ${bitrate(totalRate)} out, ${bytes(totalBytes)} sent` : ''}
  </p>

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

  <div class="list">
      <table class="tbl">
        <thead>
          <tr>
            {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed sessions" /></th>{/if}
            {#if !streamId}<th class="c-stream">Stream</th>{/if}
            <th class="c-proto">Protocol</th>
            <th class="c-client">Client</th>
            <th class="c-addr">Address</th>
            <th class="c-user">User</th>
            <th class="c-ua">Player</th>
            <th class="c-dur r">Duration</th>
            <th class="c-rate r">Rate</th>
            <th class="c-sent r">Sent</th>
            <th class="act r"><span class="sr-only">Action</span></th>
          </tr>
        </thead>
        <tbody>
          {#each rows as row (row.kind === 'group' ? `g:${row.stream}` : row.s.id)}
            {#if row.kind === 'group'}
              <tr class="grp">
                <td colspan={columns}>
                  <a href={streamHref(row.stream)} class="sname narrow">{names[row.stream] ?? row.stream}</a>
                  <span class="t-small">
                    {row.list.length === 1 ? '1 session' : `${row.list.length} sessions`}, {bitrate(row.list.reduce((sum, x) => sum + x.bitrate_bps, 0))}
                  </span>
                </td>
              </tr>
            {:else}
              {@const s = row.s}
              {@const who = clientLabel(s)}
              <tr>
                {#if auth.canOperate}
                  <td class="chk"><SelectCheck selection={sel} {order} id={String(s.id)} label="Select session {s.id}" /></td>
                {/if}
                {#if !streamId}
                  <td class="c-stream">
                    <a href={streamHref(s.stream)} class="sname narrow" title={s.stream}>{names[s.stream] ?? s.stream}</a>
                  </td>
                {/if}
                <td class="c-proto"><span class="tag kind" title="Output {s.output}">{protocolName(s.protocol)}</span>{#if s.rendition}<span class="t-meta" title="This client watches the {s.rendition} rendition"> {s.rendition}</span>{/if}</td>
                <td class="c-client" title={who.kind === 'client' ? `Known client ${who.text}` : who.kind === 'user' ? 'The user or token name' : who.kind === 'claimed' ? 'The name the client gives itself. It is not checked: anybody can claim any name.' : 'Not a known client'}>
                  <span class="who {who.kind}">{who.text}</span>{#if who.kind === 'claimed'}{' '}<span class="t-meta">(claimed)</span>{/if}
                </td>
                <td class="c-addr mono" title={[queryText(s) ? `Request parameters: ${queryText(s)}` : '', hasToken(s) ? 'The request carried a token (its value is never shown)' : ''].filter(Boolean).join('. ')}>
                  {s.ip ?? s.remote ?? '-'}{#if hasToken(s)}<span class="t-meta"> token</span>{/if}
                </td>
                <td class="c-user">{s.user ?? ''}</td>
                <td class="c-ua" title={s.user_agent ?? s.peer_info ?? ''}>{s.user_agent ?? s.client_app ?? s.peer_info ?? ''}</td>
                <td class="c-dur r num" title="Since {dateTime(s.started_at_ms)}">{duration(age(s))}</td>
                <td class="c-rate r num">{s.bitrate_bps > 0 ? bitrate(s.bitrate_bps) : '-'}</td>
                <td class="c-sent r num">{bytes(s.bytes_sent)}</td>
                <td class="act r">
                  {#if auth.canOperate}
                    <ConfirmButton
                      label="Close"
                      confirmText="Close this session?"
                      small
                      onconfirm={() => close(s)}
                    />
                  {/if}
                </td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>
    </div>

  {#if rows.length === 0}
    {#if !live.sessionsLoaded}
      <p class="t-small">Waiting for the server.</p>
    {:else if filtering && scoped.length > 0}
      <EmptyState title="No session matches these filters.">
        <button type="button" class="btn" onclick={clear}>Clear filters</button>
      </EmptyState>
    {:else if streamId}
      <EmptyState title="Nobody is watching this stream." />
    {:else}
      <EmptyState art="sessions" title="Nobody is watching." text="Viewers show up here as soon as they start playing a stream." />
    {/if}
  {/if}
</div>

<style>
  .sessions {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
  }
  .sessions.stale {
    opacity: 0.8;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .sums {
    margin: 0;
    color: var(--ink-2);
  }
  .sums strong {
    color: var(--ink);
    font-weight: 600;
  }
  .list {
    overflow-x: auto;
  }
  .tbl {
    table-layout: fixed;
  }
  .tbl td {
    padding-top: 0;
    padding-bottom: 0;
    height: 36px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tbl th.chk,
  .tbl td.chk {
    width: 40px;
  }
  .c-proto {
    width: 92px;
  }
  .c-client {
    width: 190px;
  }
  .who.client {
    font-weight: 500;
    color: var(--ink);
  }
  .who.user,
  .who.claimed,
  .who.ip,
  .who.none {
    color: var(--ink-2);
  }
  .who.ip {
    font-family: var(--mono, ui-monospace, monospace);
    font-size: var(--t-meta);
  }
  .c-addr {
    width: 190px;
  }
  .c-user {
    width: 130px;
  }
  .c-dur {
    width: 100px;
  }
  .c-rate {
    width: 110px;
  }
  .c-sent {
    width: 96px;
  }
  .tbl th.act,
  .tbl td.act {
    width: 110px;
    overflow: visible;
  }
  .c-ua {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .sname {
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  .sname:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .grp td {
    height: 32px;
    background: var(--sunk);
  }
  .grp .t-small {
    margin-left: var(--s-2);
  }

  /* Phone: each session is a small stack. */
  @media (max-width: 760px) {
    .list {
      overflow-x: visible;
    }
    .tbl,
    .tbl tbody {
      display: block;
    }
    .tbl thead {
      display: none;
    }
    .tbl tbody tr {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) minmax(0, 1fr) auto;
      grid-template-areas:
        'chk stream stream act'
        'chk client client client'
        'chk addr addr addr'
        'chk proto dur rate';
      align-items: center;
      gap: 2px var(--s-2);
      padding: var(--s-2) 0;
      border-bottom: 1px solid var(--line);
    }
    .tbl tbody tr.grp {
      display: block;
      padding: 0;
    }
    .tbl tbody td {
      display: block;
      height: auto;
      padding: 0;
      border: 0;
    }
    .tbl tbody tr:hover td {
      background: transparent;
    }
    .tbl .grp td {
      padding: var(--s-2);
    }
    .tbl .chk {
      grid-area: chk;
      width: auto;
      padding: 0 0 0 var(--s-1);
    }
    .tbl .c-stream {
      grid-area: stream;
    }
    .tbl .c-client {
      grid-area: client;
      width: auto;
    }
    .tbl .c-addr {
      grid-area: addr;
    }
    .tbl .c-proto {
      grid-area: proto;
      width: auto;
    }
    .tbl .c-dur {
      grid-area: dur;
      width: auto;
      text-align: left;
    }
    .tbl .c-rate {
      grid-area: rate;
      width: auto;
    }
    .tbl .act {
      grid-area: act;
      width: auto;
      padding: 0;
    }
    .tbl .c-user,
    .tbl .c-ua,
    .tbl .c-sent {
      display: none;
    }
  }
</style>
