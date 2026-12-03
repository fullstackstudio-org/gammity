<script lang="ts">
  // The live list of client sessions. It reads `live.sessions`, which the server pushes over the
  // WebSocket (a snapshot, then changes once a second), so nothing here polls. With `streamId`
  // the list shows only that stream's sessions (the stream page). A summary bar on top counts
  // what is going out and which clients pull it (a chip filters on its client); the rows are
  // grouped by client by default, or by stream, or listed flat. Closing sessions always asks first,
  // in a dialog, for one session or for all that are ticked.
  import type { BulkSessionsResult, SessionInfo } from '../api-types';
  import { countOf, Runner } from '../bulk.svelte';
  import { clientLabel } from '../clients';
  import { clientChips, closeQuestion, groupSessions, isNamed, appLabel, type GroupMode } from '../sessionview';
  import SearchableSelect from '../form/SearchableSelect.svelte';
  import { Selection } from '../selection.svelte';
  import BulkBar from './BulkBar.svelte';
  import SelectCheck from './SelectCheck.svelte';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { bitrate, bytes, dateTime, duration, int } from '../format';
  import { live } from '../live.svelte';
  import { streamHref } from '../router.svelte';
  import { toasts } from '../toast.svelte';
  import EmptyState from './EmptyState.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import Toolbar from './Toolbar.svelte';

  let { streamId = null, tiles = true }: { streamId?: string | null; /** Whether the summary bar shows its three totals (a page that has its own figures leaves them out). */ tiles?: boolean } = $props();

  let search = $state('');
  let streamFilter = $state('');
  let protocolFilter = $state('');
  let userFilter = $state<string | undefined>(undefined);
  let clientFilter = $state<string | undefined>(undefined);
  let mode = $state<GroupMode>('client');
  /** Groups folded away, and sessions whose details are open. */
  let folded = $state.raw<Set<string>>(new Set());
  let detailed = $state.raw<Set<number>>(new Set());

  const PROTOCOLS: Record<string, string> = { http_ts: 'HTTP-TS', hls: 'HLS', dash: 'DASH', srt: 'SRT', rtmp: 'RTMP', rtsp: 'RTSP', icecast: 'Radio' };
  const protocolName = (p: string) => PROTOCOLS[p] ?? p;

  const names = $derived(Object.fromEntries(live.streams.map((s) => [s.id, s.name])) as Record<string, string>);
  const streamName = (id: string) => names[id] || id;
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
      streamName(s.stream),
      s.output,
      protocolName(s.protocol),
      s.ip ?? s.remote ?? '',
      s.user_agent ?? '',
      s.peer_info ?? '',
      s.user ?? '',
      s.client ?? '',
      s.client_claimed ?? '',
      s.client_app ?? '',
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
        (!clientFilter || isNamed(s, clientFilter)) &&
        matches(s, q),
    );
  });

  const groups = $derived(groupSessions(visible, mode, streamName));
  const titled = $derived(mode !== 'flat');
  /** The sessions as listed (a folded group is not listed): what "select all" ticks. */
  const listed = $derived(groups.filter((g) => !titled || !folded.has(g.key)).flatMap((g) => g.sessions));
  const order = $derived(listed.map((s) => String(s.id)));
  $effect(() => sel.prune(live.sessions.map((s) => String(s.id))));

  const totalBytes = $derived(visible.reduce((sum, s) => sum + s.bytes_sent, 0));
  const totalRate = $derived(visible.reduce((sum, s) => sum + s.bitrate_bps, 0));
  const chips = $derived(clientChips(scoped));
  const filtering = $derived(search.trim() !== '' || streamFilter !== '' || protocolFilter !== '' || !!userFilter || !!clientFilter);
  const activeFilters = $derived((streamFilter !== '' ? 1 : 0) + (protocolFilter !== '' ? 1 : 0) + (userFilter ? 1 : 0) + (clientFilter ? 1 : 0));

  const showStream = $derived(!streamId && mode !== 'stream');
  const showClient = $derived(mode !== 'client');
  const columns = $derived((auth.canOperate ? 1 : 0) + (showStream ? 1 : 0) + 1 + (showClient ? 1 : 0) + 5);

  const streamChoices = $derived(streamCounts.map(([id, n]) => ({ value: id, detail: `${names[id] ?? id}, ${countOf(n, 'session')}` })));
  const userChoices = $derived(
    countBy(scoped.filter((s) => s.user), (s) => s.user ?? '').map(([user, n]) => ({ value: user, detail: countOf(n, 'session') })),
  );
  const clientChoices = $derived(chips.map((c) => ({ value: c.name, detail: countOf(c.sessions, 'session') })));
  // A client that has no sessions any more cannot be filtered on: the filter lets go of it.
  $effect(() => {
    if (clientFilter && !scoped.some((s) => isNamed(s, clientFilter!))) clientFilter = undefined;
  });

  // ---- closing sessions: always asks first, in a dialog ------------------------------------
  const sel = new Selection();
  const runner = new Runner();
  let closing = $state.raw<SessionInfo[]>([]);
  let confirmOpen = $state(false);
  let busy = $state(false);
  const question = $derived(closeQuestion(closing, streamName));

  function ask(list: SessionInfo[]) {
    if (list.length === 0) return;
    closing = list;
    confirmOpen = true;
  }
  const askSelected = () => ask(live.sessions.filter((s) => sel.has(String(s.id))));

  async function closeSessions() {
    const list = closing;
    busy = true;
    try {
      if (list.length === 1) {
        await api.delete(`/sessions/${list[0].id}`);
        live.removeSession(list[0].id);
        toasts.show('ok', 'Session closed.');
        sel.ids = new Set([...sel.ids].filter((id) => id !== String(list[0].id)));
      } else {
        runner.running = true;
        runner.label = 'Closing';
        runner.total = list.length;
        runner.done = 0;
        const result = await api.post<BulkSessionsResult>('/bulk/sessions', { action: 'disconnect', ids: list.map((s) => String(s.id)) });
        for (const r of result.results) if (r.ok) live.removeSession(Number(r.id));
        runner.results = result.results.map((r) => ({ id: r.id, ok: r.ok, error: r.error?.message }));
        sel.ids = new Set(result.results.filter((r) => !r.ok).map((r) => r.id));
        if (result.done > 0) toasts.show(result.failed === 0 ? 'ok' : 'warn', `${countOf(result.done, 'session')} closed.`);
      }
      confirmOpen = false;
    } catch (e) {
      toasts.show('bad', `Could not close ${list.length === 1 ? 'the session' : 'the sessions'}. ${errorText(e)}`);
    } finally {
      runner.running = false;
      busy = false;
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

  function toggle(set: Set<string>, key: string): Set<string> {
    const next = new Set(set);
    if (!next.delete(key)) next.add(key);
    return next;
  }
  /** The session whose details are shown in the dialog. */
  let shownId = $state<number | null>(null);
  let detailOpen = $state(false);
  const shownSession = $derived(shownId == null ? undefined : live.sessions.find((x) => x.id === shownId));
  function showDetail(id: number) {
    shownId = id;
    detailOpen = true;
  }
  /** A click on the row opens the details, unless it was on a control inside the row. */
  function rowClick(e: MouseEvent, id: number) {
    if ((e.target as HTMLElement).closest('a, button, input, label')) return;
    showDetail(id);
  }
  /** The player of a session: the name it was given, else its user agent. */
  function playerOf(x: { player?: string | null; user_agent?: string | null }): string {
    return x.player ?? x.user_agent ?? '';
  }
  function toggleDetail(id: number) {
    const next = new Set(detailed);
    if (!next.delete(id)) next.add(id);
    detailed = next;
  }

  function queryText(s: SessionInfo): string {
    return (s.query ?? []).map((p) => (p.value ? `${p.key}=${p.value}` : p.key)).join('&');
  }
  const hasToken = (s: SessionInfo) => (s.query ?? []).some((p) => /token|key|auth/i.test(p.key));
  const addressOf = (s: SessionInfo) => s.ip ?? s.remote ?? '';
  function numbers(g: { sessions: unknown[]; streams: number; rate: number }): string {
    const parts = [countOf(g.sessions.length, 'session')];
    if (mode === 'client' && g.streams > 1) parts.push(countOf(g.streams, 'stream'));
    parts.push(bitrate(g.rate));
    return parts.join(' · ');
  }
  const sessionWord = (n: number) => (n === 1 ? 'session' : 'sessions');
</script>

<div class="sessions" class:stale={live.stale}>
  {#if tiles || chips.length > 0}
  <section class="sum" aria-label={tiles ? 'Summary' : 'Clients'}>
    {#if tiles}
    <dl class="tiles">
      <div><dd class="num">{int(visible.length)}</dd><dt>{sessionWord(visible.length)}</dt></div>
      <div><dd class="num">{bitrate(totalRate)}</dd><dt>going out</dt></div>
      <div><dd class="num">{bytes(totalBytes)}</dd><dt>sent</dt></div>
    </dl>
    {/if}
    {#if chips.length > 0}
      <ul class="chips" aria-label="Clients">
        {#each chips as c (c.name)}
          <li>
            <button type="button" class="cchip" aria-pressed={clientFilter === c.name} onclick={() => (clientFilter = clientFilter === c.name ? undefined : c.name)} title="Show only {c.name}">
              <span class="cn">{c.name}</span>{#if c.kind === 'claimed'}<span class="cm">claimed</span>{/if}
              <span class="cs num">{countOf(c.streams, 'stream')} · {bitrate(c.rate)}</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
  {/if}

  <Toolbar
    bind:query={search}
    placeholder={streamId ? 'Search client, address or protocol' : 'Search stream, client, address or protocol'}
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
      <div class="seg" role="group" aria-label="Group sessions by">
        <button type="button" aria-pressed={mode === 'client'} onclick={() => (mode = 'client')}>By client</button>
        {#if !streamId}<button type="button" aria-pressed={mode === 'stream'} onclick={() => (mode = 'stream')}>By stream</button>{/if}
        <button type="button" aria-pressed={mode === 'flat'} onclick={() => (mode = 'flat')}>Flat list</button>
      </div>
    {/snippet}
  </Toolbar>

  {#if auth.canOperate}
    <BulkBar selection={sel} noun="session" {order} {runner}>
      <button type="button" class="btn danger small" disabled={busy} onclick={askSelected}>Close {countOf(sel.count, 'session')}…</button>
    </BulkBar>
  {/if}

  {#if groups.length > 0}
    <table class="tbl">
      <thead>
        <tr>
          {#if auth.canOperate}<th class="chk"><SelectCheck selection={sel} {order} label="Select all listed sessions" /></th>{/if}
          {#if showStream}<th class="c-stream">Stream</th>{/if}
          <th class="c-proto">Protocol</th>
          {#if showClient}<th class="c-client">Client</th>{/if}
          <th class="c-ua">Player</th>
          <th class="c-dur r">Duration</th>
          <th class="c-rate r">Rate</th>
          <th class="c-sent r">Sent</th>
          <th class="act r"><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      {#each groups as g (g.key)}
        <tbody>
          {#if titled}
            {@const open = !folded.has(g.key)}
            <tr class="grp">
              {#if auth.canOperate}
                <td class="chk"><SelectCheck selection={sel} order={g.sessions.map((s) => String(s.id))} label="Select all sessions of {g.title}" /></td>
              {/if}
              <td colspan={columns - (auth.canOperate ? 1 : 0)}>
                <div class="gh">
                  <button type="button" class="fold" aria-expanded={open} aria-label="{open ? 'Fold' : 'Unfold'} {g.title}" onclick={() => (folded = toggle(folded, g.key))}>
                    <Icon name="chevron" size={14} />
                  </button>
                  <span class="gt">
                    {#if g.kind === 'stream'}<a href={streamHref(g.sessions[0].stream)} class="sname">{g.title}</a>{:else}<span class="who {g.kind}">{g.title}</span>{/if}
                    {#if g.kind === 'claimed'}<span class="t-meta"> (claimed)</span>{/if}
                  </span>
                  {#if g.app}<span class="app" title="The application this client names">{g.app}</span>{/if}
                  {#if g.kind !== 'ip' && g.addresses.length > 0}
                    <span class="addr mono">{g.addresses.slice(0, 2).join(', ')}{g.addresses.length > 2 ? ` +${g.addresses.length - 2}` : ''}</span>
                  {/if}
                  <span class="sp"></span>
                  <span class="gn num">{numbers(g)}</span>
                </div>
              </td>
            </tr>
          {/if}
          {#if !titled || !folded.has(g.key)}
            {#each g.sessions as s (s.id)}
              {@const who = clientLabel(s)}
              {@const open = detailed.has(s.id)}
              <tr class="row" class:picked={sel.has(String(s.id))} onclick={(e) => rowClick(e, s.id)}>
                {#if auth.canOperate}
                  <td class="chk"><SelectCheck selection={sel} {order} id={String(s.id)} label="Select session {s.id}" /></td>
                {/if}
                {#if showStream}
                  <td class="c-stream">
                    <button type="button" class="more" aria-haspopup="dialog" aria-label="Details of session {s.id}" onclick={() => showDetail(s.id)}><Icon name="info" size={14} /></button>
                    <a href={streamHref(s.stream)} class="sname" title={s.stream}>{streamName(s.stream)}</a>{#if s.rendition}<span class="t-meta" title="This client watches the {s.rendition} rendition"> {s.rendition}</span>{/if}
                  </td>
                {/if}
                <td class="c-proto">
                  {#if !showStream}<button type="button" class="more" aria-haspopup="dialog" aria-label="Details of session {s.id}" onclick={() => showDetail(s.id)}><Icon name="info" size={14} /></button>{/if}<span class="tag kind" title="Output {s.output}">{protocolName(s.protocol)}</span>
                </td>
                {#if showClient}
                  <td class="c-client" title={who.kind === 'claimed' ? 'The name the client gives itself. It is not checked: anybody can claim any name.' : ''}>
                    <span class="who {who.kind}">{who.text}</span>{#if who.kind === 'claimed'}{' '}<span class="t-meta">(claimed)</span>{/if}
                    {#if who.kind !== 'ip' && addressOf(s)}<div class="addr mono">{addressOf(s)}</div>{/if}
                  </td>
                {/if}
                <td class="c-ua" title={s.user_agent ?? ''}>{#if playerOf(s)}<span class="ua">{playerOf(s)}</span>{:else}<span class="t-meta">-</span>{/if}</td>
                <td class="c-dur r num" title="Since {dateTime(s.started_at_ms)}">{duration(age(s))}</td>
                <td class="c-rate r num">{s.bitrate_bps > 0 ? bitrate(s.bitrate_bps) : '-'}</td>
                <td class="c-sent r num">{bytes(s.bytes_sent)}</td>
                <td class="act r">
                  {#if auth.canOperate}
                    <button type="button" class="btn small" aria-label="Close session {s.id}" onclick={() => ask([s])}>Close</button>
                  {/if}
                </td>
              </tr>
            {/each}
          {/if}
        </tbody>
      {/each}
    </table>
  {:else}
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


<Modal title="Session details" bind:open={detailOpen} wide>
  {#if shownSession}
    {@const d = shownSession}
    <dl class="kv">
                      <div><dt>Stream</dt><dd>{streamName(d.stream)} <span class="mono t-meta">{d.stream}</span></dd></div>
                      <div><dt>Output</dt><dd class="mono">{d.output}</dd></div>
                      <div><dt>Address</dt><dd class="mono">{d.remote ?? d.ip ?? '-'}</dd></div>
                      {#if d.client}<div><dt>Known client</dt><dd>{d.client}</dd></div>{/if}
                      {#if d.client_claimed}<div><dt>Claimed name</dt><dd>{d.client_claimed} <span class="t-meta">not checked</span></dd></div>{/if}
                      {#if d.user}<div><dt>User</dt><dd>{d.user}</dd></div>{/if}
                      {#if d.client_app}<div><dt>Application</dt><dd>{appLabel(d.client_app)} <span class="mono t-meta">{d.client_app}</span></dd></div>{/if}
                      {#if d.player}<div><dt>Player</dt><dd>{d.player}</dd></div>{/if}
      {#if d.user_agent}<div><dt>User agent</dt><dd class="mono wrap">{d.user_agent}</dd></div>{/if}
                      {#if d.peer_info}<div><dt>Peer</dt><dd class="mono">{d.peer_info}</dd></div>{/if}
                      {#if queryText(d)}<div><dt>Request</dt><dd class="mono">{queryText(d)}{#if hasToken(d)} <span class="t-meta">(token values are never shown)</span>{/if}</dd></div>{/if}
                      <div><dt>Started</dt><dd>{dateTime(d.started_at_ms)}</dd></div>
                      <div><dt>Session</dt><dd class="mono">{d.id}</dd></div>
                    </dl>
  {:else}
    <p class="t-meta">This session has ended.</p>
  {/if}
  {#snippet footer()}
    {#if auth.canOperate && shownSession}
      <button type="button" class="btn danger" onclick={() => { detailOpen = false; ask([shownSession!]); }}>Close session</button>
    {/if}
    <button type="button" class="btn primary" onclick={() => (detailOpen = false)}>Done</button>
  {/snippet}
</Modal>

<Modal title={question.title} bind:open={confirmOpen}>
  <p class="ask">{question.text}</p>
  {#if closing.length > 1}
    <ul class="asklist">
      {#each closing.slice(0, 6) as s (s.id)}
        <li><span class="sname">{streamName(s.stream)}</span> <span class="t-meta">{clientLabel(s).text}{addressOf(s) && clientLabel(s).text !== addressOf(s) ? `, ${addressOf(s)}` : ''}</span></li>
      {/each}
      {#if closing.length > 6}<li class="t-meta">and {closing.length - 6} more</li>{/if}
    </ul>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (confirmOpen = false)}>Cancel</button>
    <button type="button" class="btn danger solid" disabled={busy} onclick={closeSessions}>{closing.length === 1 ? 'Close session' : `Close ${closing.length} sessions`}</button>
  {/snippet}
</Modal>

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

  /* Summary bar */
  .sum {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3) var(--s-5);
    padding: var(--s-3) var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  .tiles {
    display: flex;
    gap: var(--s-5);
    margin: 0;
  }
  .tiles div {
    display: flex;
    flex-direction: column-reverse;
  }
  .tiles dd {
    margin: 0;
    font-size: var(--t-figure);
    font-weight: 600;
    color: var(--ink);
  }
  .tiles dt {
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
    list-style: none;
    margin: 0;
    padding: 0 0 0 var(--s-5);
    border-left: 1px solid var(--line);
  }
  .cchip {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
    padding: 4px 10px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-pill);
    background: var(--paper);
    color: var(--ink);
    font: inherit;
    font-size: var(--t-meta);
    cursor: pointer;
    transition: background-color 120ms ease, border-color 120ms ease;
  }
  .cchip:hover {
    background: var(--sunk);
  }
  .cchip[aria-pressed='true'] {
    background: var(--navy-tint);
    border-color: var(--navy-edge);
    color: var(--navy);
  }
  .cn {
    font-weight: 600;
  }
  .cm {
    color: var(--ink-3);
    font-size: var(--t-small);
  }
  .cs {
    color: var(--ink-2);
  }

  /* Table */
  .tbl {
    table-layout: fixed;
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    border-collapse: separate;
    border-spacing: 0;
  }
  .tbl thead th {
    position: sticky;
    top: 0;
    z-index: 2;
    background: var(--paper);
    border-bottom: 1px solid var(--line);
  }
  .tbl td {
    padding-top: 0;
    padding-bottom: 0;
    height: 64px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    border-bottom: 1px solid var(--line);
    font-variant-numeric: tabular-nums;
  }
  .tbl tbody:last-of-type tr:last-child td {
    border-bottom: 0;
  }
  .tbl th.chk,
  .tbl td.chk {
    width: 40px;
  }
  .c-proto {
    width: 96px;
  }
  .c-client {
    width: 24%;
  }
  .c-dur {
    width: 92px;
  }
  .c-rate {
    width: 112px;
  }
  .c-sent {
    width: 100px;
  }
  .tbl th.act,
  .tbl td.act {
    width: 84px;
    overflow: visible;
  }
  .c-client {
    line-height: 1.25;
  }
  .row {
    cursor: pointer;
  }
  .row:hover td {
    background: var(--sunk);
  }
  .c-ua {
    max-width: 280px;
  }
  .ua {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 32ch;
    color: var(--ink-2);
  }
  .wrap {
    white-space: normal;
    word-break: break-word;
  }
  .row.picked td {
    background: var(--navy-tint);
  }
  .sname {
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  a.sname:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .who.client {
    font-weight: 600;
    color: var(--ink);
  }
  .who.user {
    font-weight: 500;
    color: var(--ink);
  }
  .who.claimed,
  .who.none {
    color: var(--ink-2);
  }
  .who.ip {
    font-family: var(--font-mono);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .addr {
    color: var(--ink-3);
    font-size: var(--t-small);
  }

  /* Group header */
  .grp td {
    height: 44px;
    background: var(--sunk);
  }
  .gh {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .gt {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .app {
    padding: 1px 8px;
    border-radius: var(--r-pill);
    background: var(--paper);
    border: 1px solid var(--line);
    color: var(--ink-2);
    font-size: var(--t-small);
  }
  .gn {
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
  .sp {
    flex: 1;
  }
  .fold,
  .more {
    display: inline-grid;
    place-items: center;
    width: 22px;
    height: 22px;
    margin-right: 4px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--ink-3);
    cursor: pointer;
    vertical-align: middle;
  }
  .fold:hover,
  .more:hover {
    background: var(--line);
    color: var(--ink);
  }
  .fold[aria-expanded='true'] :global(svg),

  /* Details of one session */
  .kv {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
    gap: var(--s-2) var(--s-5);
    margin: 0;
  }
  .kv div {
    min-width: 0;
  }
  .kv dt {
    font-size: var(--t-small);
    color: var(--ink-3);
  }
  .kv dd {
    margin: 0;
    overflow-wrap: anywhere;
    font-size: var(--t-meta);
  }

  /* The dialog */
  .ask {
    margin: 0;
    color: var(--ink-2);
  }
  .asklist {
    margin: var(--s-3) 0 0;
    padding-left: var(--s-4);
    display: grid;
    gap: 2px;
  }

  /* Phone: each session is a small card. */
  @media (max-width: 760px) {
    .sum {
      padding: var(--s-3);
    }
    .chips {
      padding-left: 0;
      border-left: 0;
    }
    .tbl,
    .tbl tbody {
      display: block;
    }
    .tbl {
      border: 0;
      background: transparent;
    }
    .tbl thead {
      display: none;
    }
    .tbl tbody {
      margin-bottom: var(--s-3);
      border: 1px solid var(--line);
      border-radius: var(--r-panel);
      background: var(--paper);
      overflow: hidden;
    }
    .tbl tbody tr.row {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) auto;
      grid-template-areas:
        'chk stream act'
        'chk client client'
        'chk proto rate'
        'chk dur sent';
      align-items: center;
      gap: 2px var(--s-3);
      padding: var(--s-3);
      border-bottom: 1px solid var(--line);
    }
    .tbl tbody tr.grp,
    .tbl tbody td {
      display: block;
      height: auto;
      padding: 0;
      border: 0;
      white-space: normal;
    }
    .tbl .grp td {
      padding: var(--s-2) var(--s-3);
    }
    .tbl tr.grp td.chk {
      display: none;
    }
    .gh {
      flex-wrap: wrap;
      gap: var(--s-2);
    }
    .gn {
      flex-basis: 100%;
      padding-left: 26px;
    }
      .tbl .chk {
      grid-area: chk;
      width: auto;
    }
    .tbl .c-stream {
      grid-area: stream;
      font-size: var(--t-body);
    }
    .tbl .c-client {
      grid-area: client;
      width: auto;
    }
    .tbl .c-proto {
      grid-area: proto;
      width: auto;
    }
    .tbl .c-dur {
      grid-area: dur;
      width: auto;
      text-align: left;
      color: var(--ink-2);
    }
    .tbl .c-rate {
      grid-area: rate;
      width: auto;
    }
    .tbl .c-sent {
      grid-area: sent;
      width: auto;
      color: var(--ink-2);
    }
    .tbl .act {
      grid-area: act;
      width: auto;
    }
  }
</style>
