<script lang="ts">
  // The audit log (Config > Audit log, administrators only): who changed what, when and from
  // where. The server keeps one record per change, with the diff of the config; secrets are never
  // in it (a secret that changed shows as a changed placeholder). Filters narrow the list, a row
  // opens to its diff, and "Show more" reads the next page (GET /audit, docs/operations.md).
  import type { AuditActor, AuditChange, AuditRecord, AuditRecords, AuditStatus, ConfigVersions } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { dateTime, int } from '../lib/format';
  import { toasts } from '../lib/toast.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import { settingsHref } from '../lib/router.svelte';

  const PAGE = 50;
  const ACTORS: { key: AuditActor; label: string }[] = [
    { key: 'user', label: 'Dashboard user' },
    { key: 'token', label: 'API token' },
    { key: 'loopback', label: 'Localhost' },
    { key: 'file', label: 'Config file' },
    { key: 'system', label: 'System' },
  ];
  const actorLabel = (a: AuditActor) => ACTORS.find((x) => x.key === a)?.label ?? a;

  let from = $state('');
  let to = $state('');
  let actor = $state('');
  let action = $state('');
  let target = $state('');

  let records = $state.raw<AuditRecord[]>([]);
  let cursor = $state<string | null>(null);
  let status = $state<AuditStatus | null>(null);
  let loading = $state(false);
  let moreLoading = $state(false);
  let failure = $state<string | null>(null);
  let open = $state<Record<number, boolean>>({});
  let seq = 0;
  // The revisions that still have a saved version (Config > Versions): a revision of a record
  // links to its version when there is one.
  let versions = $state<Set<string>>(new Set());

  const rangeOk = $derived(from === '' || to === '' || from <= to);
  const filtering = $derived(from !== '' || to !== '' || actor !== '' || action.trim() !== '' || target.trim() !== '');

  function query(): URLSearchParams {
    const q = new URLSearchParams();
    if (from) q.set('from', from);
    if (to) q.set('to', to);
    if (actor) q.set('actor', actor);
    if (action.trim()) q.set('action', action.trim());
    if (target.trim()) q.set('target', target.trim());
    return q;
  }

  async function refresh() {
    const mine = ++seq;
    if (!rangeOk || !auth.canAdmin) return;
    loading = true;
    failure = null;
    const q = query();
    q.set('limit', String(PAGE));
    try {
      const page = await api.get<AuditRecords>(`/audit?${q}`);
      if (mine !== seq) return;
      records = page.records;
      cursor = page.next_cursor ?? null;
      status = page.status;
      open = {};
    } catch (e) {
      if (mine === seq) failure = errorText(e);
    } finally {
      if (mine === seq) loading = false;
    }
  }

  async function loadVersions() {
    if (!auth.canAdmin) return;
    try {
      const list = await api.get<ConfigVersions>('/config/history');
      versions = new Set(list.versions.map((v) => v.revision));
    } catch {
      // An older server without versions: the revisions stay plain text.
    }
  }

  $effect(() => {
    void auth.canAdmin;
    void loadVersions();
  });

  async function more() {
    if (!cursor || moreLoading) return;
    moreLoading = true;
    const q = query();
    q.set('limit', String(PAGE));
    q.set('cursor', cursor);
    const mine = seq;
    try {
      const page = await api.get<AuditRecords>(`/audit?${q}`);
      if (mine !== seq) return;
      records = [...records, ...page.records];
      cursor = page.next_cursor ?? null;
      status = page.status;
    } catch (e) {
      toasts.show('bad', `Could not load more of the audit log. ${errorText(e)}`);
    } finally {
      moreLoading = false;
    }
  }

  // Reload when a filter changes; typing waits a moment so one request is not sent per key.
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    void [from, to, actor, action, target, auth.canAdmin];
    clearTimeout(timer);
    timer = setTimeout(() => void refresh(), 250);
    return () => clearTimeout(timer);
  });

  function clearFilters() {
    from = '';
    to = '';
    actor = '';
    action = '';
    target = '';
  }

  const time = (r: AuditRecord) => Date.parse(r.time);
  const toggle = (i: number) => (open = { ...open, [i]: !open[i] });

  /** Who did it: the name when there is one, else what kind of actor it was. */
  function who(r: AuditRecord): string {
    return r.actor_name || actorLabel(r.actor);
  }

  /** A value of a change as text. */
  function show(value: unknown): string {
    return typeof value === 'string' ? JSON.stringify(value) : JSON.stringify(value, null, 1);
  }

  const hasDetail = (r: AuditRecord) =>
    (r.changes?.length ?? 0) > 0 || r.detail != null || r.revision_before != null || r.revision_after != null;

  function summary(r: AuditRecord): string {
    const n = r.changes?.length ?? 0;
    if (n === 0) return '';
    return `${n}${r.changes_truncated ? '+' : ''} ${n === 1 ? 'change' : 'changes'}`;
  }

  const secret = (c: AuditChange) => c.changed === true;
</script>

<PageHeader title="Audit log" context="Who changed what, when and from where." />

<div class="audit">
  {#if !auth.canAdmin}
    <p class="note">The audit log is only shown to administrators.</p>
  {:else}
    <form class="controls" onsubmit={(e) => e.preventDefault()}>
      <div class="row">
        <label class="pick">
          <span class="t-label">From</span>
          <input class="field" type="date" bind:value={from} max={to || undefined} aria-label="From date" />
        </label>
        <label class="pick">
          <span class="t-label">To</span>
          <input class="field" type="date" bind:value={to} min={from || undefined} aria-label="To date" />
        </label>
        <span class="t-small tz">Days are UTC.</span>
        <label class="pick">
          <span class="t-label">Who</span>
          <select class="field" bind:value={actor} aria-label="Who">
            <option value="">Everybody</option>
            {#each ACTORS as a (a.key)}
              <option value={a.key}>{a.label}</option>
            {/each}
          </select>
        </label>
        <label class="pick">
          <span class="t-label">Action</span>
          <input class="field" type="search" bind:value={action} placeholder="stream, user.create" aria-label="Action" />
        </label>
        <label class="pick">
          <span class="t-label">Target</span>
          <input class="field" type="search" bind:value={target} placeholder="Stream id or user" aria-label="Target" />
        </label>
        {#if filtering}<button type="button" class="link" onclick={clearFilters}>Clear filters</button>{/if}
      </div>
    </form>

    {#if !rangeOk}
      <p class="note">Pick a start date that is not after the end date.</p>
    {:else if failure}
      <p class="note bad" role="alert">Could not load the audit log. {failure}</p>
    {/if}
    {#if status && !status.enabled}
      <p class="note" role="status">The audit log is switched off, so nothing new is recorded. <a href={settingsHref('storage')}>Turn it on in Storage &amp; DVR</a>.</p>
    {:else if status && !status.writable}
      <p class="note bad" role="alert">
        The audit log cannot be written: changes are being made without a record. Check the permissions and the free space of the data directory.
      </p>
    {:else if status && status.dropped > 0}
      <p class="note bad" role="alert">{int(status.dropped)} audit records were lost since gammity started.</p>
    {/if}

    <section class="scroll" aria-label="Audit records">
      <table class="tbl">
        <thead>
          <tr>
            <th class="tog"><span class="sr">Details</span></th>
            <th>Time</th>
            <th>Who</th>
            <th>Action</th>
            <th>Target</th>
            <th>From</th>
            <th>Result</th>
          </tr>
        </thead>
        <tbody>
          {#each records as r, i (`${r.time}-${i}`)}
            <tr class:failed={r.result !== 'ok'}>
              <td class="tog">
                {#if hasDetail(r)}
                  <button
                    type="button"
                    class="expand"
                    aria-expanded={!!open[i]}
                    aria-controls={`audit-detail-${i}`}
                    aria-label={`Details of ${r.action}`}
                    onclick={() => toggle(i)}
                  ><Icon name="chevron" size={14} /></button>
                {/if}
              </td>
              <td class="num" title={r.time}>{dateTime(time(r))}</td>
              <td>
                {who(r)}
                <div class="muted t-small">{actorLabel(r.actor)}{r.role ? `, ${r.role}` : ''}</div>
              </td>
              <td>
                <span class="tag kind mono">{r.action}</span>
                {#if summary(r)}<span class="t-small muted"> {summary(r)}</span>{/if}
              </td>
              <td class="mono">{r.target ?? ''}</td>
              <td class="mono">{r.ip ?? ''}</td>
              <td>{r.result === 'ok' ? 'OK' : 'Failed'}</td>
            </tr>
            {#if open[i]}
              <tr class="detail" id={`audit-detail-${i}`}>
                <td></td>
                <td colspan="6">
                  {#if r.revision_before || r.revision_after}
                    <p class="t-small muted mono">
                      Config revision
                      {#if r.revision_before && versions.has(r.revision_before)}<a href={`#/settings/backup/versions?rev=${r.revision_before}`} aria-label={`Version ${r.revision_before}`}>{r.revision_before}</a>{:else}{r.revision_before ?? '-'}{/if}
                      →
                      {#if r.revision_after && versions.has(r.revision_after)}<a href={`#/settings/backup/versions?rev=${r.revision_after}`} aria-label={`Version ${r.revision_after}`}>{r.revision_after}</a>{:else}{r.revision_after ?? '-'}{/if}
                    </p>
                  {/if}
                  {#if (r.changes?.length ?? 0) > 0}
                    <table class="diff" aria-label={`Changes of ${r.action}`}>
                      <thead><tr><th>Path</th><th>Before</th><th>After</th></tr></thead>
                      <tbody>
                        {#each r.changes ?? [] as c (c.path)}
                          <tr>
                            <td class="mono path">{c.path}</td>
                            <td>
                              {#if secret(c)}
                                <span class="tag">secret changed</span>
                              {:else if c.before === undefined}
                                <span class="muted">(not set)</span>
                              {:else}
                                <code class="val del">{show(c.before)}</code>
                              {/if}
                            </td>
                            <td>
                              {#if secret(c)}
                                <span class="muted">hidden</span>
                              {:else if c.after === undefined}
                                <span class="muted">(removed)</span>
                              {:else}
                                <code class="val add">{show(c.after)}</code>
                              {/if}
                            </td>
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                    {#if r.changes_truncated}
                      <p class="t-small muted">There were more changes than are kept in the record.</p>
                    {/if}
                  {/if}
                  {#if r.detail != null}
                    <pre class="val">{JSON.stringify(r.detail, null, 1)}</pre>
                  {/if}
                </td>
              </tr>
            {/if}
          {:else}
            <tr>
              <td colspan="7" class="empty">
                {#if loading}
                  <span class="muted">Loading…</span>
                {:else if filtering}
                  <EmptyState title="Nothing matches these filters." text="Widen the dates or clear a filter.">
                    <button type="button" class="btn" onclick={clearFilters}>Clear filters</button>
                  </EmptyState>
                {:else}
                  <EmptyState art="history" title="Nothing has been recorded yet." text="Every change to the config, every sign-in and every restore is listed here." />
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if cursor}
        <div class="more">
          <button type="button" class="btn" onclick={more} disabled={moreLoading}>{moreLoading ? 'Loading…' : 'Show more'}</button>
        </div>
      {/if}
    </section>
  {/if}
</div>

<style>
  .audit {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 14px;
  }
  .pick {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .tz {
    white-space: nowrap;
  }
  .scroll {
    overflow-x: auto;
  }
  .muted {
    color: var(--muted);
  }
  .tog {
    width: 2rem;
    padding-right: 0;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .expand {
    all: unset;
    cursor: pointer;
    width: 1.5rem;
    display: grid;
    place-items: center;
    color: var(--ink-2);
  }
  .expand :global(svg) {
    transition: transform 120ms ease;
  }
  .expand[aria-expanded='true'] :global(svg) {
    transform: rotate(90deg);
  }
  .expand:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  tr.failed td {
    color: var(--alarm);
  }
  tr.detail > td {
    background: var(--paper);
    padding-top: 8px;
    padding-bottom: 12px;
  }
  .diff {
    border-collapse: collapse;
    width: 100%;
    font-size: 13px;
  }
  .diff th {
    text-align: left;
    font-weight: 600;
    color: var(--muted);
    padding: 2px 8px 4px 0;
  }
  .diff td {
    vertical-align: top;
    padding: 3px 8px 3px 0;
    border-top: 1px solid var(--line);
  }
  .path {
    white-space: nowrap;
  }
  .val {
    display: block;
    max-width: 38rem;
    white-space: pre-wrap;
    word-break: break-word;
    font-family: var(--mono, ui-monospace, monospace);
    font-size: 12.5px;
    margin: 0;
  }
  .add {
    color: var(--ok, inherit);
  }
  .del {
    color: var(--alarm);
  }
  .empty {
    padding: 0 !important;
    text-align: center;
    border-bottom: 0 !important;
  }
  .note a {
    color: var(--navy);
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
