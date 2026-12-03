<script lang="ts">
  // The programme guide: is it fresh (the health line), what is on now and next in each channel
  // and which stream shows it, then where the guide comes from (sources) and what is published
  // (exports). Status is polled every few seconds; nothing here needs the socket.
  import { untrack } from 'svelte';
  import type { EpgChannelInfo, EpgExportStatus, EpgSourceStatus } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { absoluteUrl, ago, copyText, span } from '../lib/epg';
  import { bytes, clockShort, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { settingsHref, streamHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import EpgMapDialog, { type MapTarget } from '../lib/components/EpgMapDialog.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import StatusMark from '../lib/components/StatusMark.svelte';
  import Toolbar from '../lib/components/Toolbar.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import { auth } from '../lib/auth.svelte';
  import '../lib/stack-table.css';

  const STATUS_POLL_MS = 5000;
  const CHANNEL_POLL_MS = 30_000;
  const CHANNEL_LIMIT = 300;

  let sources = $state<EpgSourceStatus[] | null>(null);
  let exports = $state<EpgExportStatus[] | null>(null);
  let failure = $state<string | null>(null);
  let refreshing = $state<Record<string, boolean>>({});
  /** Ticks every second so "12 s ago" stays right between polls. */
  let now = $state(Date.now());

  let search = $state('');
  let sourceFilter = $state('');
  let channels = $state<EpgChannelInfo[] | null>(null);
  let channelFailure = $state<string | null>(null);
  let mapping = $state<MapTarget | null>(null);
  let reload = $state(0);

  $effect(() => {
    const timer = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(timer);
  });

  $effect(() => {
    let alive = true;
    let timer: number | undefined;
    async function poll() {
      try {
        const [s, e] = await Promise.all([
          api.get<EpgSourceStatus[]>('/epg/sources'),
          api.get<EpgExportStatus[]>('/epg/exports'),
        ]);
        if (!alive) return;
        sources = s;
        exports = e;
        failure = null;
      } catch (err) {
        if (!alive) return;
        failure = errorText(err);
      }
      if (alive) timer = window.setTimeout(poll, STATUS_POLL_MS);
    }
    void poll();
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  // The channel list reloads when the search or the source changes (after a short pause while
  // typing) and every 30 seconds, so now and next stay current.
  $effect(() => {
    const q = search.trim();
    const source = sourceFilter;
    void reload;
    let alive = true;
    let timer: number | undefined;
    async function load() {
      const params = new URLSearchParams({ limit: String(CHANNEL_LIMIT) });
      if (q) params.set('q', q);
      if (source) params.set('source', source);
      try {
        const list = await api.get<EpgChannelInfo[]>(`/epg/channels?${params}`);
        if (!alive) return;
        channels = list;
        channelFailure = null;
      } catch (err) {
        if (!alive) return;
        channelFailure = errorText(err);
      }
      if (alive) timer = window.setTimeout(load, CHANNEL_POLL_MS);
    }
    timer = window.setTimeout(load, untrack(() => channels) === null ? 0 : 250);
    return () => {
      alive = false;
      window.clearTimeout(timer);
    };
  });

  async function refresh(source: EpgSourceStatus) {
    refreshing = { ...refreshing, [source.id]: true };
    try {
      await api.post(`/epg/sources/${encodeURIComponent(source.id)}/refresh`);
      toasts.show('ok', `Refreshing source ${source.id}.`);
      // Show the new state soon instead of waiting for the next poll.
      window.setTimeout(async () => {
        try {
          sources = await api.get<EpgSourceStatus[]>('/epg/sources');
        } catch {
          // The regular poll reports problems.
        }
      }, 1200);
    } catch (e) {
      toasts.show('bad', `Source ${source.id} was not refreshed. ${errorText(e)}`);
    } finally {
      refreshing = { ...refreshing, [source.id]: false };
    }
  }

  async function copy(path: string) {
    const url = absoluteUrl(path);
    if (await copyText(url)) toasts.show('ok', 'Link copied.');
    else toasts.show('warn', `Could not copy the link. Select it by hand: ${url}`);
  }

  const eitDone = (s: EpgSourceStatus) =>
    s.eit ? `${int(s.eit.schedule_complete)} of ${int(s.eit.services)} services complete` : '';

  const sourceNames = $derived((sources ?? []).map((s) => s.id));
  const streamsByChannel = $derived.by(() => {
    const map: Record<string, string[]> = {};
    for (const [id, cfg] of Object.entries(live.streamConfig)) {
      const epg = cfg.epg as { source?: unknown; channel?: unknown } | undefined;
      if (typeof epg?.source === 'string' && typeof epg.channel === 'string') {
        (map[`${epg.source}/${epg.channel}`] ??= []).push(id);
      }
    }
    return map;
  });
  const canMap = $derived(live.canEditConfig && auth.canAdmin);

  /** The one line that answers "is the guide fresh?". */
  const health = $derived.by((): { mark: 'onair' | 'degraded' | 'starting' | 'error'; text: string } | null => {
    if (!sources || sources.length === 0) return null;
    const failing = sources.filter((s) => s.state === 'error');
    const waiting = sources.filter((s) => s.state === 'pending');
    const n = sources.length;
    const noun = `${n} ${n === 1 ? 'source' : 'sources'}`;
    const brokenExports = (exports ?? []).filter((e) => e.state === 'error').length;
    const tail = brokenExports > 0 ? `, ${brokenExports} ${brokenExports === 1 ? 'export' : 'exports'} failing` : '';
    if (failing.length > 0) {
      const times = failing.map((s) => Date.parse(s.last_error_at ?? '')).filter((t) => !Number.isNaN(t));
      const last = times.length > 0 ? `, last failure ${clockShort(Math.max(...times))}` : '';
      return { mark: failing.length === n ? 'error' : 'degraded', text: `${noun}: ${failing.length} failing${last}${tail}` };
    }
    if (waiting.length > 0) return { mark: 'starting', text: `${noun}: ${waiting.length} still loading${tail}` };
    const channelsTotal = sources.reduce((a, s) => a + s.channels, 0);
    const events = sources.reduce((a, s) => a + s.events, 0);
    return { mark: brokenExports > 0 ? 'degraded' : 'onair', text: `${noun}, all loaded. ${int(channelsTotal)} channels, ${int(events)} programmes${tail}` };
  });

  const stateMark = (s: 'ok' | 'pending' | 'error') => (s === 'ok' ? 'onair' : s === 'pending' ? 'starting' : 'error');
</script>

<PageHeader title="EPG" context="Is the programme guide fresh, and what is on now." />

<div class="pg" class:stale={live.stale}>
  {#if failure}
    <p class="warn" role="alert">Could not load the guide status: {failure}. Check that gammity is still running.</p>
  {/if}

  {#if sources !== null && sources.length === 0}
    <EmptyState
      art="epg"
      title="No EPG source."
      text="Add an XMLTV file or URL, or read the guide from the signal of a stream, and the channels show up here."
    >
      {#if canMap}<a class="btn primary" href={settingsHref('epg')}>Add EPG source</a>{/if}
    </EmptyState>
  {:else if sources !== null}
    {#if health}
      <div class="health sunk" role="status" aria-label="Guide health">
        <StatusMark status={health.mark} word={false} />
        <span class="htext">{health.text}</span>
        <a class="manage" href={settingsHref('epg')}>Manage sources</a>
      </div>
    {/if}

    <section class="section" aria-labelledby="channels-title">
      <h2 id="channels-title" class="t-section">Channels</h2>
      {#snippet sourcePick()}
        <label class="pick">
          <span class="t-meta">Source</span>
          <SearchableSelect
            id="epg-source-filter"
            label="Source"
            options={sourceNames.map((id) => ({ value: id }))}
            bind:value={() => sourceFilter || undefined, (v) => (sourceFilter = v ?? '')}
            clearable
            noneLabel="All sources"
            placeholder="All sources"
            mono
          />
        </label>
      {/snippet}
      <Toolbar bind:query={search} placeholder="Search by name or channel id" searchLabel="Search channels" filters={sourceNames.length > 1 ? sourcePick : undefined} activeFilters={sourceFilter ? 1 : 0}>
        {#snippet trailing()}
          {#if channels}
            <span class="t-meta count">
              <span class="num">{int(channels.length)}</span>
              {channels.length === 1 ? 'channel' : 'channels'}{#if channels.length >= CHANNEL_LIMIT}, narrow the search to see others{/if}
            </span>
          {/if}
        {/snippet}
      </Toolbar>
      {#if channelFailure}
        <p class="warn" role="alert">Could not load the channels: {channelFailure}.</p>
      {:else if channels === null}
        <p class="muted" aria-busy="true">Loading channels.</p>
      {:else if channels.length === 0}
        <EmptyState
          art="epg"
          title={search || sourceFilter ? 'No channel matches this search.' : 'No channels yet.'}
          text={search || sourceFilter ? undefined : 'They appear once a source has loaded.'}
        />
      {:else}
        <div class="scroll">
          <table class="tbl narrow stack">
            <thead>
              <tr><th>Channel</th><th>Source</th><th>Now</th><th>Next</th><th>Stream</th></tr>
            </thead>
            <tbody>
              {#each channels as c (`${c.source}/${c.id}`)}
                {@const users = streamsByChannel[`${c.source}/${c.id}`] ?? []}
                <tr>
                  <td class="first">
                    <div>
                      <div class="strong">{c.names[0]?.text ?? c.id}</div>
                      <div class="t-small muted">{c.id}</div>
                    </div>
                  </td>
                  <td data-label="Source">{c.source}</td>
                  <td data-label="Now">
                    {#if c.now}
                      <div>{c.now.title}</div>
                      <div class="t-small num muted">{span(c.now)}</div>
                    {:else}
                      <span class="muted">{c.events > 0 ? 'Nothing on air' : 'No programmes kept'}</span>
                    {/if}
                  </td>
                  <td data-label="Next">
                    {#if c.next}
                      <div>{c.next.title}</div>
                      <div class="t-small num muted">{span(c.next)}</div>
                    {:else}
                      <span class="muted">-</span>
                    {/if}
                  </td>
                  <td data-label="Stream">
                    {#each users as id (id)}
                      <a class="tag kind" href={streamHref(id)}>{live.streamConfig[id]?.name || id}</a>
                    {:else}
                      {#if canMap}
                        <button type="button" class="btn small" onclick={() => (mapping = { source: c.source, channel: c.id, name: c.names[0]?.text ?? c.id })}>Map to stream</button>
                      {:else}
                        <span class="muted">Not used</span>
                      {/if}
                    {/each}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="section" aria-labelledby="sources-title">
      <h2 id="sources-title" class="t-section">Sources</h2>
      {#if sources === null}
        <p class="muted">Loading sources.</p>
      {:else}
        <div class="scroll">
          <table class="tbl narrow stack">
            <thead>
              <tr>
                <th>Source</th><th>Location</th><th>State</th><th>Last success</th>
                <th class="r">Channels</th><th class="r">Programmes</th><th>Schedule read from the signal</th>
                {#if live.canEditConfig}<th class="r"><span class="sr-only">Action</span></th>{/if}
              </tr>
            </thead>
            <tbody>
              {#each sources as s (s.id)}
                <tr>
                  <td class="first">
                    <div>
                      <div class="strong">{s.id}</div>
                      <span class="t-small muted">{s.kind}</span>
                    </div>
                  </td>
                  <td class="loc" data-label="Location" title={s.location}>{s.location || '-'}</td>
                  <td data-label="State">
                    <StatusMark
                      status={stateMark(s.state)}
                      label={s.state === 'ok' ? 'Loaded' : s.state === 'pending' ? 'Waiting' : 'Failed'}
                    />
                    {#if s.refreshing}<span class="t-small muted"> refreshing</span>{/if}
                  </td>
                  <td class="num" data-label="Last success" title={s.last_success ?? ''}>{ago(s.last_success, now)}</td>
                  <td class="r num" data-label="Channels">{int(s.channels)}</td>
                  <td class="r num" data-label="Programmes">{int(s.events)}</td>
                  <td class="num" data-label="Signal schedule">
                    {#if s.eit}
                      {eitDone(s)}
                      {#if s.eit.dropped_sections > 0 || s.eit.invalid_sections > 0}
                        <div class="t-small muted">{int(s.eit.invalid_sections)} damaged, {int(s.eit.dropped_sections)} dropped sections</div>
                      {/if}
                    {:else}
                      <span class="muted">-</span>
                    {/if}
                  </td>
                  {#if live.canEditConfig}
                    <td class="r">
                      <button type="button" class="btn small" disabled={refreshing[s.id] || s.refreshing} onclick={() => refresh(s)}>Refresh now</button>
                    </td>
                  {/if}
                </tr>
                {#if s.last_error || s.warnings.length > 0}
                  <tr class="note">
                    <td colspan={live.canEditConfig ? 8 : 7}>
                      {#if s.last_error}
                        <div class="bad">
                          Last refresh failed {ago(s.last_error_at, now)}: {s.last_error}.
                          {#if s.channels > 0}The data from the last success is still used.{/if}
                        </div>
                      {/if}
                      {#each s.warnings as w, i (i)}<div class="t-small muted">{w}</div>{/each}
                    </td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="section" aria-labelledby="exports-title">
      <h2 id="exports-title" class="t-section">Exports</h2>
      {#if exports === null}
        <p class="muted">Loading exports.</p>
      {:else if exports.length === 0}
        <EmptyState art="epg" title="Nothing is exported." text="Combine sources into one XMLTV document for other players, as a file and as a link.">
          {#if canMap}<a class="btn" href={settingsHref('epg')}>Add an export</a>{/if}
        </EmptyState>
      {:else}
        <div class="scroll">
          <table class="tbl narrow stack">
            <thead>
              <tr>
                <th>Export</th><th>State</th><th>Last write</th><th class="r">Channels</th><th class="r">Programmes</th>
                <th class="r">Size</th><th>Where</th>
              </tr>
            </thead>
            <tbody>
              {#each exports as e (e.id)}
                <tr>
                  <td class="first">
                    <div>
                      <div class="strong">{e.id}</div>
                      <div class="t-small muted">
                        {e.sources.length === 0 ? 'no sources' : e.sources.join(', ')}, {e.days}
                        {e.days === 1 ? 'day' : 'days'}
                      </div>
                    </div>
                  </td>
                  <td data-label="State">
                    <StatusMark
                      status={stateMark(e.state)}
                      label={e.state === 'ok' ? 'Ready' : e.state === 'pending' ? 'Waiting for sources' : 'Error'}
                    />
                  </td>
                  <td class="num" data-label="Last write">
                    {#if e.file}
                      <span title={e.last_write ?? ''}>{ago(e.last_write, now)}</span>
                    {:else}
                      <span class="muted">no file</span>
                    {/if}
                  </td>
                  <td class="r num" data-label="Channels">{int(e.channels)}</td>
                  <td class="r num" data-label="Programmes">{int(e.programmes)}</td>
                  <td class="r num size" data-label="Size" title={`${bytes(e.gz_bytes)} compressed`}>{bytes(e.bytes)}</td>
                  <td class="where" data-label="Where"><div>
                    {#if e.file}
                      <div class="line"><span class="t-small muted">File</span> <span class="mono">{e.file}</span></div>
                    {/if}
                    {#if e.url_xml}
                      {#each [e.url_xml, e.url_gz ?? ''] as path (path)}
                        {#if path}
                          <div class="line">
                            <a class="mono" href={path} target="_blank" rel="noopener">{path}</a>
                            <button type="button" class="btn small" aria-label={`Copy the link to ${path}`} onclick={() => copy(path)}>Copy link</button>
                          </div>
                        {/if}
                      {/each}
                    {/if}
                    <div class="line">
                      <a class="mono" href={e.api_xml} target="_blank" rel="noopener" title="For signed-in users">{e.api_xml}</a>
                    </div>
                  </div></td>
                </tr>
                {#if e.last_error || e.warnings.length > 0}
                  <tr class="note">
                    <td colspan="7">
                      {#if e.last_error}
                        <div class="bad">Problem {ago(e.last_error_at, now)}: {e.last_error}.</div>
                      {/if}
                      {#each e.warnings as w, i (i)}<div class="t-small muted">{w}</div>{/each}
                    </td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {:else if !failure}
    <p class="muted" aria-busy="true">Loading the guide.</p>
  {/if}
</div>

<EpgMapDialog bind:target={mapping} onsaved={() => reload++} />

<style>
  .section {
    gap: var(--s-3);
  }
  .section + .section {
    margin-top: var(--s-4);
  }
  h2 {
    margin: 0;
  }
  .health {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-3);
    padding: var(--s-3) var(--s-4);
  }
  .htext {
    font-weight: 500;
  }
  .manage {
    margin-left: auto;
    color: var(--navy);
    font-weight: 500;
    text-decoration: none;
  }
  .manage:hover {
    text-decoration: underline;
  }
  .scroll {
    overflow-x: auto;
  }
  .count {
    color: var(--ink-2);
    padding-inline: var(--s-2);
  }
  .strong {
    font-weight: 500;
  }
  .muted {
    color: var(--ink-2);
    margin: 0;
  }
  .warn {
    margin: 0;
    padding: var(--s-3) var(--s-4);
    background: var(--warn-tint);
    border-radius: var(--r-control);
  }
  .loc {
    max-width: 320px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--t-meta);
  }
  td.size {
    white-space: nowrap;
  }
  .where .line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    padding: 2px 0;
    font-size: var(--t-meta);
  }
  .where a {
    color: var(--navy);
    text-decoration: none;
  }
  .where a:hover {
    text-decoration: underline;
  }
  tr.note td {
    padding-top: 0;
  }
  .tbl tbody tr.note:hover td {
    background: transparent;
  }
  .bad {
    color: var(--alarm);
  }
  .pick {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  a.tag.kind {
    text-decoration: none;
    margin-right: 4px;
  }
  a.tag.kind:hover {
    color: var(--navy);
    background: var(--navy-tint);
  }
</style>
