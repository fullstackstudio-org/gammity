<script lang="ts">
  // Settings, EPG: every guide source on one row. What the guide is read from, how it is doing and
  // what it is published as (the XMLTV file or link made from it). A row opens the page of the
  // source. The defaults for the EIT gammity generates sit under the table.
  import { untrack } from 'svelte';
  import type { EpgSourceStatus } from '../../lib/api-types';
  import { ago } from '../../lib/epg';
  import { live } from '../../lib/live.svelte';
  import { epgSourceHref, newEpgSourceHref } from '../../lib/nav';
  import { streamHref } from '../../lib/router.svelte';
  import type { Node } from '../../lib/schema';
  import {
    channelIdOf,
    exportReadsAll,
    filterRows,
    otherSources,
    publishPlaces,
    servicesText,
    sortRows,
    sourceRows,
    statusKind,
    statusText,
    summaryLine,
    type Row,
    type SortKey,
    type SourceKind,
    type SourceRow,
  } from '../../lib/epgsettings';
  import Field from '../../lib/form/Field.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import { hasValue } from '../../lib/streamkeys';
  import EmptyState from '../../lib/components/EmptyState.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import Toggle from '../../lib/components/Toggle.svelte';
  import Toolbar from '../../lib/components/Toolbar.svelte';
  import type { BodyApi } from '../SettingsForm.svelte';
  import '../../lib/stack-table.css';

  let { api, statuses }: { api: BodyApi; statuses: EpgSourceStatus[] | null } = $props();

  const epg = (): Row => (api.draft.epg ??= {});
  untrack(() => {
    epg().defaults ??= {};
  });

  const streamName = (id: string) => live.streamConfig[id]?.name || undefined;
  const sources = $derived<Row[]>(api.draft.epg?.sources ?? []);
  const exports = $derived<Row[]>(api.draft.epg?.exports ?? []);
  const rows = $derived(sourceRows(sources, exports, statuses ?? [], streamName));
  const everything = $derived(exports.filter(exportReadsAll));

  let query = $state('');
  let kind = $state<SourceKind | ''>('');
  let problems = $state(false);
  let sort = $state<SortKey>('title');
  let dir = $state<1 | -1>(1);
  let now = $state(Date.now());
  $effect(() => {
    const t = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(t);
  });

  const shown = $derived(sortRows(filterRows(rows, query, kind, problems), sort, dir));

  function by(key: SortKey) {
    if (sort === key) dir = dir === 1 ? -1 : 1;
    else {
      sort = key;
      dir = 1;
    }
  }
  const ariaSort = (key: SortKey) => (sort === key ? (dir === 1 ? 'ascending' : 'descending') : 'none');

  function open(row: SourceRow) {
    window.location.hash = epgSourceHref(row.id);
  }
  function rowKey(e: KeyboardEvent, row: SourceRow) {
    if (e.key === 'Enter' && e.target === e.currentTarget) open(row);
  }

  const defaultProps = $derived.by((): Record<string, Node> => {
    const node = api.nodeAt('epg.defaults');
    return node ? (api.model.shape(node).node.properties ?? {}) : {};
  });
  const defaults = $derived(api.draft.epg?.defaults);
  /** The defaults most people never change; they sit under "More options". */
  const DEFAULT_MORE = ['charset', 'schedule_days', 'max_bitrate_kbps'];

  /**
   * A switch of the defaults that is empty while it follows the built-in value (on): the switch
   * shows that value, and turning it to the built-in value again empties the setting.
   */
  const builtIn = (key: string): boolean => (defaultProps[key]?.default as boolean | undefined) ?? true;
  const switchOf = (key: string): boolean => (defaults?.[key] as boolean | null | undefined) ?? builtIn(key);
  function setSwitch(key: string, next: boolean) {
    if (!defaults) return;
    defaults[key] = next === builtIn(key) ? undefined : next;
  }
  /** Channel ids only matter once there is a guide source (or the renames already exist). */
  const showIdMap = $derived(rows.length > 0 || exports.length > 0 || Object.keys(api.draft.epg?.id_map ?? {}).length > 0);

  const mark = (r: SourceRow) => {
    const k = statusKind(r.status);
    return k === 'ok' ? 'onair' : k === 'pending' ? 'starting' : k === 'error' ? 'error' : 'off';
  };
  const activeFilters = $derived((kind ? 1 : 0) + (problems ? 1 : 0));
  const MAX_CHIPS = 2;
</script>

{#if rows.length === 0}
  <section class="block">
    <EmptyState
      art="epg"
      title="No guide source yet."
      text="A guide source is where the programme guide comes from: the broadcast of a stream (EIT), or an XMLTV file or URL. Add one, then choose how it is published."
    >
      {#if api.editable}<a class="btn primary" href={newEpgSourceHref()}>Add guide source</a>{/if}
    </EmptyState>
  </section>
{:else}
  <section class="block" aria-labelledby="g-title">
    <div class="bhead">
      <h3 id="g-title">Guide sources</h3>
      <p>Where each guide comes from, how it is doing, and the XMLTV file or link made from it. Open a row to change either.</p>
    </div>
    <p class="summary" data-summary>{summaryLine(rows, exports)}</p>
    {#each everything as e (e.id)}
      <p class="note" role="note">Published file <span class="mono">{e.id}</span> is made from every guide source.</p>
    {/each}

    <Toolbar bind:query placeholder="Search by name, stream, file or channel id" searchLabel="Search guide sources" {activeFilters}>
      {#snippet filters()}
        <label class="fl">
          <span class="t-meta">Type</span>
          <select class="field compact" bind:value={kind} aria-label="Type of guide source">
            <option value="">All types</option>
            <option value="eit">From the broadcast (EIT)</option>
            <option value="xmltv">From XMLTV</option>
            <option value="hook">From a hook</option>
          </select>
        </label>
        <label class="inl"><input type="checkbox" bind:checked={problems} /> Only sources with an error</label>
      {/snippet}
      {#snippet trailing()}
        <span class="t-meta count"><span class="num">{shown.length}</span> of {rows.length}</span>
      {/snippet}
      {#snippet primary()}
        {#if api.editable}<a class="btn primary" href={newEpgSourceHref()}><Icon name="plus" size={15} /> Add guide source</a>{/if}
      {/snippet}
    </Toolbar>

    {#if shown.length === 0}
      <EmptyState title="No guide source matches." text="Change the search or the filters." />
    {:else}
      <div class="scroll">
        <table class="tbl stack" data-epg-table>
          <thead>
            <tr>
              <th aria-sort={ariaSort('title')}><button type="button" onclick={() => by('title')}>Channel / stream {sort === 'title' ? (dir === 1 ? '↑' : '↓') : ''}</button></th>
              <th aria-sort={ariaSort('type')}><button type="button" onclick={() => by('type')}>Guide source {sort === 'type' ? (dir === 1 ? '↑' : '↓') : ''}</button></th>
              <th aria-sort={ariaSort('status')}><button type="button" onclick={() => by('status')}>Status {sort === 'status' ? (dir === 1 ? '↑' : '↓') : ''}</button></th>
              <th aria-sort={ariaSort('published')}><button type="button" onclick={() => by('published')}>Published as {sort === 'published' ? (dir === 1 ? '↑' : '↓') : ''}</button></th>
            </tr>
          </thead>
          <tbody>
            {#each shown as r (r.index)}
              {@const say = statusText(r.status, (t) => ago(t, now))}
              <tr class="go" tabindex="0" onclick={() => open(r)} onkeydown={(e) => rowKey(e, r)} data-source={r.id}>
                <td class="first">
                  <div>
                    <a class="name" href={epgSourceHref(r.id)} onclick={(e) => e.stopPropagation()}>{r.title}</a>
                    {#if r.title !== r.id}<div class="t-small muted mono">{r.id}</div>{/if}
                  </div>
                </td>
                <td data-label="Guide source">
                  <div class="from">
                    <span class="tag kind" title={r.kind === 'eit' ? 'Read from the broadcast (EIT)' : r.kind === 'hook' ? 'Fetched through a hook' : 'Read from an XMLTV document'}>{r.kind === 'eit' ? 'EIT' : r.kind === 'hook' ? 'Hook' : 'XMLTV'}</span>
                    <span class="sentence">
                      {#if r.stream}
                        From the broadcast of stream
                        <a href={streamHref(r.stream)} onclick={(e) => e.stopPropagation()}>{r.streamName ?? r.stream}</a>, {servicesText(r.cfg.services)}
                      {:else}
                        {r.sentence}
                      {/if}
                    </span>
                  </div>
                </td>
                <td data-label="Status">
                  <div class="stat">
                    <StatusMark status={mark(r)} word={false} />
                    <div>
                      <div class:bad={statusKind(r.status) === 'error'}>{say.main}{#if statusKind(r.status) === 'ok' && say.detail}{' · ' + say.detail}{/if}</div>
                      {#if statusKind(r.status) === 'error' && say.detail}<div class="t-small bad clip" title={say.detail}>{say.detail}</div>{/if}
                    </div>
                  </div>
                </td>
                <td data-label="Published as">
                  {#if r.exports.length === 0}
                    <span class="muted">{everything.length > 0 ? 'In the file of every source' : 'Not published'}</span>
                  {:else}
                    <div class="chips">
                      {#each r.exports.slice(0, MAX_CHIPS) as e (e.id)}
                        {@const places = publishPlaces(e)}
                        {@const cid = channelIdOf(e)}
                        <span class="chip" title={[e.file, e.http ? `/epg/${e.id}.xml` : '', cid ? `channel id ${cid}` : ''].filter(Boolean).join(' · ')}>
                          <span class="file mono">{places.length > 0 ? places.join(', ') : 'API only'}</span>
                          {#if cid}<span class="cid mono">{cid}</span>{/if}
                          {#if otherSources(e, r.id).length > 0}<span class="also">+{otherSources(e, r.id).length}</span>{/if}
                        </span>
                      {/each}
                      {#if r.exports.length > MAX_CHIPS}<span class="t-small muted">+{r.exports.length - MAX_CHIPS} more</span>{/if}
                    </div>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
{/if}

<div class="fs-list">
  <FormSection
    title="Guide in a stream's own signal"
    intro="When a stream sends a programme guide (EIT) in its output, it starts from these values. A stream can set its own. Empty means the built-in value shown beside the field."
    moreChanged={DEFAULT_MORE.filter((k) => hasValue(defaults?.[k])).length}
    moreKey="epg-defaults"
  >
    {#if defaults}
      <div class="fs-grid">
        {#if defaultProps.language}
          <div data-setting="epg.defaults.language">
            <Field node={defaultProps.language} bind:value={defaults.language} path="epg.defaults.language" label="Language of the texts" help="A three-letter code such as eng or nld." />
          </div>
        {/if}
        {#if defaultProps.present_following}
          <div data-setting="epg.defaults.present_following">
            <Toggle
              checked={switchOf('present_following')}
              onchange={(v) => setSwitch('present_following', v)}
              label="Send now and next"
              help="Sends what is on now and what follows."
              note={`Default: ${builtIn('present_following') ? 'on' : 'off'}`}
              disabled={!api.editable || api.saving}
            />
          </div>
        {/if}
        {#if defaultProps.schedule}
          <div data-setting="epg.defaults.schedule">
            <Toggle
              checked={switchOf('schedule')}
              onchange={(v) => setSwitch('schedule', v)}
              label="Send the schedule"
              help="Sends the programmes of the coming days as well."
              note={`Default: ${builtIn('schedule') ? 'on' : 'off'}`}
              disabled={!api.editable || api.saving}
            />
          </div>
        {/if}
      </div>
    {/if}

    {#snippet more()}
      {#if defaults}
        <div class="fs-grid">
          {#if defaultProps.charset}
            <div data-setting="epg.defaults.charset">
              <Field node={defaultProps.charset} bind:value={defaults.charset} path="epg.defaults.charset" label="Text encoding" help="How the texts are written into the signal. Leave utf8 unless a receiver cannot read it." />
            </div>
          {/if}
          {#if defaultProps.schedule_days}
            <div data-setting="epg.defaults.schedule_days">
              <Field node={defaultProps.schedule_days} bind:value={defaults.schedule_days} path="epg.defaults.schedule_days" label="Days of schedule" help="How many days ahead the schedule covers, 1 to 14." />
            </div>
          {/if}
          {#if defaultProps.max_bitrate_kbps}
            <div data-setting="epg.defaults.max_bitrate_kbps">
              <Field node={defaultProps.max_bitrate_kbps} bind:value={defaults.max_bitrate_kbps} path="epg.defaults.max_bitrate_kbps" label="Largest bitrate (kbit/s)" help="The guide never takes more than this from the stream." />
            </div>
          {/if}
        </div>
      {/if}
    {/snippet}
  </FormSection>

  {#if api.nodeAt('epg.id_map') && api.draft.epg && showIdMap}
    <FormSection
      title="Channel ids"
      intro="Replaces a channel id in every guide source and every published file, old id on the left, new id on the right. Applied before the renames of a source or of a published file."
    >
      <div class="fs-grid" data-setting="epg.id_map">
        <div class="fs-wide">
          <Field node={api.nodeAt('epg.id_map') as Node} bind:value={api.draft.epg.id_map} path="epg.id_map" label="Channel id renames" help="" />
        </div>
      </div>
    </FormSection>
  {/if}
</div>

<style>
  .block {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  /* The table of sources comes before the settings sections, with space between. */
  .block {
    margin-bottom: var(--s-6);
  }
  .bhead h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  .bhead p {
    margin: 2px 0 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
    max-width: 70ch;
  }
  .summary {
    margin: 0;
    font-weight: 500;
  }
  .note {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    background: var(--navy-tint);
    border-radius: var(--r-control);
    font-size: var(--t-meta);
  }
  .fl {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
  }
  .count {
    color: var(--ink-2);
    padding-inline: var(--s-2);
  }
  .scroll {
    overflow-x: auto;
  }
  tr.go {
    cursor: pointer;
  }
  tr.go:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .name {
    font-weight: 500;
    color: var(--ink);
    text-decoration: none;
  }
  .name:hover {
    color: var(--navy);
    text-decoration: underline;
  }
  .muted {
    color: var(--ink-2);
  }
  .from {
    display: flex;
    align-items: baseline;
    gap: var(--s-2);
  }
  .sentence {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .sentence a,
  .from a {
    color: var(--navy);
    text-decoration: none;
  }
  .sentence a:hover {
    text-decoration: underline;
  }
  .stat {
    display: flex;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .stat :global(svg) {
    margin-top: 4px;
  }
  .bad {
    color: var(--alarm);
  }
  .clip {
    max-width: 280px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-1);
    align-items: center;
  }
  .chip {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
    max-width: 100%;
    padding: 1px 8px;
    border: 1px solid var(--line);
    border-radius: 4px;
    background: var(--paper);
    font-size: var(--t-meta);
    line-height: 20px;
  }
  .file {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cid {
    color: var(--navy);
    padding-left: 6px;
    border-left: 1px solid var(--line);
  }
  .also {
    color: var(--ink-2);
  }
  @media (max-width: 640px) {
    .from {
      flex-direction: column;
      gap: var(--s-1);
    }
  }
</style>
