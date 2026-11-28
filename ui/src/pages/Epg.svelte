<script lang="ts">
  // The programme guide: where it comes from (sources), what is published (exports) and what is on
  // now and next per channel. Status is polled every few seconds; nothing here needs the socket.
  import type { EpgChannelInfo, EpgExportStatus, EpgSourceStatus } from '../lib/api-types';
  import { api, errorText } from '../lib/api';
  import { auth } from '../lib/auth.svelte';
  import { absoluteUrl, ago, copyText, span } from '../lib/epg';
  import { bytes, int } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import EpgStateMark from '../lib/components/EpgStateMark.svelte';
  import SearchableSelect from '../lib/form/SearchableSelect.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';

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

  // The channel browser reloads when the search or the source changes (after a short pause while
  // typing) and every 30 seconds, so now and next stay current.
  $effect(() => {
    const q = search.trim();
    const source = sourceFilter;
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
    timer = window.setTimeout(load, channels === null ? 0 : 250);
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

  function sourceState(s: EpgSourceStatus): 'ok' | 'pending' | 'error' {
    return s.state;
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
</script>

<PageHeader title="EPG" context="Where the programme guide comes from, where it goes and what is on now." />

<div class="pg" class:stale={live.stale}>
  {#if failure}
    <div class="panel warnbox">Could not load the guide status: {failure}. Check that gammity is still running.</div>
  {/if}

  <section class="panel" aria-labelledby="sources-title">
    <div class="panel-head">
      <h2 id="sources-title">Sources</h2>
      <span class="t-small">XMLTV files and URLs, and EIT read from the signal of a stream.</span>
    </div>
    {#if sources === null}
      <p class="empty muted">Loading sources.</p>
    {:else if sources.length === 0}
      <p class="empty">
        <Icon name="epg" size={18} />
        <span>
          No guide sources yet. Add one under <span class="mono">epg.sources</span> in the config: an XMLTV file or URL
          (<span class="mono">url</span> or <span class="mono">path</span>) or a stream whose EIT you want to read
          (<span class="mono">"type": "eit"</span>).
        </span>
      </p>
    {:else}
      <div class="scroll">
        <table class="tbl">
          <thead>
            <tr>
              <th>Source</th><th>Location</th><th>State</th><th>Last success</th>
              <th class="r">Channels</th><th class="r">Events</th><th>EIT schedule</th>
              {#if auth.canOperate}<th class="r">Action</th>{/if}
            </tr>
          </thead>
          <tbody>
            {#each sources as s (s.id)}
              <tr>
                <td>
                  <div class="strong">{s.id}</div>
                  <span class="tag kind">{s.kind}</span>
                </td>
                <td class="mono loc" title={s.location}>{s.location || '-'}</td>
                <td>
                  <EpgStateMark state={sourceState(s)} />
                  {#if s.refreshing}<span class="t-small"> refreshing</span>{/if}
                </td>
                <td class="num" title={s.last_success ?? ''}>{ago(s.last_success, now)}</td>
                <td class="r num">{int(s.channels)}</td>
                <td class="r num">{int(s.events)}</td>
                <td class="num">
                  {#if s.eit}
                    {eitDone(s)}
                    {#if s.eit.dropped_sections > 0 || s.eit.invalid_sections > 0}
                      <div class="t-small">
                        {int(s.eit.invalid_sections)} damaged, {int(s.eit.dropped_sections)} dropped sections
                      </div>
                    {/if}
                  {:else}
                    <span class="muted">-</span>
                  {/if}
                </td>
                {#if auth.canOperate}
                  <td class="r">
                    <button
                      type="button"
                      class="btn small"
                      disabled={refreshing[s.id] || s.refreshing}
                      onclick={() => refresh(s)}
                    >
                      Refresh now
                    </button>
                  </td>
                {/if}
              </tr>
              {#if s.last_error || s.warnings.length > 0}
                <tr class="note">
                  <td colspan={auth.canOperate ? 8 : 7}>
                    {#if s.last_error}
                      <div class="bad">
                        Last refresh failed {ago(s.last_error_at, now)}: {s.last_error}.
                        {#if s.channels > 0}The data from the last success is still used.{/if}
                      </div>
                    {/if}
                    {#each s.warnings as w, i (i)}<div class="t-small">{w}</div>{/each}
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>

  <section class="panel" aria-labelledby="exports-title">
    <div class="panel-head">
      <h2 id="exports-title">Exports</h2>
      <span class="t-small">XMLTV for other players, as a file and as a link.</span>
    </div>
    {#if exports === null}
      <p class="empty muted">Loading exports.</p>
    {:else if exports.length === 0}
      <p class="empty">
        <Icon name="epg" size={18} />
        <span>
          Nothing is exported. Add an entry under <span class="mono">epg.exports</span> to combine sources into one
          XMLTV document, with <span class="mono">file</span> to write it to disk and <span class="mono">http</span> to
          serve it at <span class="mono">/epg/&lt;id&gt;.xml</span>.
        </span>
      </p>
    {:else}
      <div class="scroll">
        <table class="tbl">
          <thead>
            <tr>
              <th>Export</th><th>State</th><th>Last write</th><th class="r">Channels</th><th class="r">Programmes</th>
              <th class="r">Size</th><th>Where</th>
            </tr>
          </thead>
          <tbody>
            {#each exports as e (e.id)}
              <tr>
                <td>
                  <div class="strong">{e.id}</div>
                  <div class="t-small">
                    {e.sources.length === 0 ? 'no sources' : e.sources.join(', ')}, {e.days}
                    {e.days === 1 ? 'day' : 'days'}
                  </div>
                </td>
                <td>
                  <EpgStateMark
                    state={e.state}
                    labels={{ ok: 'Ready', pending: 'Waiting for sources', error: 'Error' }}
                  />
                </td>
                <td class="num">
                  {#if e.file}
                    <span title={e.last_write ?? ''}>{ago(e.last_write, now)}</span>
                  {:else}
                    <span class="muted">no file</span>
                  {/if}
                </td>
                <td class="r num">{int(e.channels)}</td>
                <td class="r num">{int(e.programmes)}</td>
                <td class="r num size" title={`${bytes(e.gz_bytes)} compressed`}>{bytes(e.bytes)}</td>
                <td class="where">
                  {#if e.file}
                    <div class="line"><span class="t-small">File</span> <span class="mono">{e.file}</span></div>
                  {/if}
                  {#if e.url_xml}
                    {#each [e.url_xml, e.url_gz ?? ''] as path (path)}
                      {#if path}
                        <div class="line">
                          <a class="mono" href={path} target="_blank" rel="noopener">{path}</a>
                          <button
                            type="button"
                            class="btn small"
                            aria-label={`Copy the link to ${path}`}
                            onclick={() => copy(path)}
                          >
                            Copy link
                          </button>
                        </div>
                      {/if}
                    {/each}
                  {/if}
                  <div class="line">
                    <a class="mono" href={e.api_xml} target="_blank" rel="noopener" title="For logged-in users">{e.api_xml}</a>
                  </div>
                </td>
              </tr>
              {#if e.last_error || e.warnings.length > 0}
                <tr class="note">
                  <td colspan="7">
                    {#if e.last_error}
                      <div class="bad">Problem {ago(e.last_error_at, now)}: {e.last_error}.</div>
                    {/if}
                    {#each e.warnings as w, i (i)}<div class="t-small">{w}</div>{/each}
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>

  <section class="panel" aria-labelledby="channels-title">
    <div class="panel-head">
      <h2 id="channels-title">Channels</h2>
      <span class="t-small">What is on now and next in each channel the sources know.</span>
    </div>
    <div class="bar">
      <label class="search">
        <span class="sr-only">Search channels</span>
        <input type="search" class="field" bind:value={search} placeholder="Search by name or channel id" />
      </label>
      <label class="pick">
        <span class="t-label">Source</span>
        <span class="pickbox">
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
        </span>
      </label>
      {#if channels}
        <span class="t-label">
          Showing <strong class="num ink">{int(channels.length)}</strong>
          {#if channels.length >= CHANNEL_LIMIT}, narrow the search to see others{/if}
        </span>
      {/if}
    </div>
    {#if channelFailure}
      <p class="empty bad">Could not load the channels: {channelFailure}.</p>
    {:else if channels === null}
      <p class="empty muted">Loading channels.</p>
    {:else if channels.length === 0}
      <p class="empty muted">
        {search || sourceFilter ? 'No channel matches this search.' : 'No channels yet. They appear once a source has loaded.'}
      </p>
    {:else}
      <div class="scroll tall">
        <table class="tbl">
          <thead>
            <tr><th>Channel</th><th>Source</th><th>Now</th><th>Next</th><th>Used by</th></tr>
          </thead>
          <tbody>
            {#each channels as c (`${c.source}/${c.id}`)}
              {@const users = streamsByChannel[`${c.source}/${c.id}`] ?? []}
              <tr>
                <td>
                  <div class="strong">{c.names[0]?.text ?? c.id}</div>
                  <div class="mono muted">{c.id}</div>
                </td>
                <td>{c.source}</td>
                <td>
                  {#if c.now}
                    <div>{c.now.title}</div>
                    <div class="t-small num">{span(c.now)}</div>
                  {:else}
                    <span class="muted">{c.events > 0 ? 'Nothing on air' : 'No programmes kept'}</span>
                  {/if}
                </td>
                <td>
                  {#if c.next}
                    <div>{c.next.title}</div>
                    <div class="t-small num">{span(c.next)}</div>
                  {:else}
                    <span class="muted">-</span>
                  {/if}
                </td>
                <td>
                  {#each users as id (id)}
                    <a class="tag kind" href={`#/streams/${encodeURIComponent(id)}`}>{id}</a>
                  {:else}
                    <span class="muted">-</span>
                  {/each}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
</div>

<style>
  .panel-head h2 {
    font-size: 14px;
    font-weight: 600;
  }
  .panel-head .t-small {
    font-weight: 400;
  }
  .scroll {
    overflow-x: auto;
  }
  .scroll.tall {
    max-height: 560px;
    overflow-y: auto;
  }
  .empty {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    margin: 0;
    padding: 18px 16px;
    line-height: 1.5;
    color: var(--ink);
  }
  .empty.muted {
    color: var(--muted);
  }
  .empty.bad {
    color: var(--alarm);
  }
  .strong {
    font-weight: 600;
  }
  .loc {
    max-width: 320px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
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
  }
  .where a {
    color: var(--accent);
    text-decoration: none;
  }
  .where a:hover {
    text-decoration: underline;
  }
  tr.note td {
    padding-top: 0;
    background: var(--surface-2);
  }
  .bad {
    color: var(--alarm);
  }
  .warnbox {
    padding: 12px 16px;
    border-color: var(--caution);
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px 16px;
    padding: 12px 16px;
    border-bottom: 1px solid var(--line);
  }
  .search {
    flex: 1 1 240px;
    max-width: 380px;
  }
  .search .field {
    width: 100%;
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
  .ink {
    color: var(--ink);
  }
  .muted {
    color: var(--muted);
  }
  a.tag.kind {
    text-decoration: none;
    margin-right: 4px;
  }
  a.tag.kind:hover {
    border-color: var(--accent);
    color: var(--accent);
  }
</style>
