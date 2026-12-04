<script lang="ts">
  // The page of one guide source (Settings, EPG, one row of the table): where its guide comes from
  // and, right under it, where it is published (the export). Everything is one change: Save in the
  // bar below shows the review of the config as for any other setting.
  import { untrack } from 'svelte';
  import type { EpgSourceStatus } from '../../lib/api-types';
  import { api as http, errorText } from '../../lib/api';
  import { ago } from '../../lib/epg';
  import { int } from '../../lib/format';
  import { live } from '../../lib/live.svelte';
  import { EPG_NEW, epgSourceHref } from '../../lib/nav';
  import { settingsHref, streamHref } from '../../lib/router.svelte';
  import { toasts } from '../../lib/toast.svelte';
  import type { Node } from '../../lib/schema';
  import {
    exportReadsAll,
    exportUses,
    exportsOf,
    guideSentence,
    newExport,
    newSourceId,
    publishedAs,
    renameInExport,
    sourceKind,
    statusText,
    withoutSource,
    type Row,
    type SourceKind,
  } from '../../lib/epgsettings';
  import Field from '../../lib/form/Field.svelte';
  import { refOptions } from '../../lib/form/refs';
  import FormSection from '../../lib/form/FormSection.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import { hasValue } from '../../lib/streamkeys';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import type { BodyApi } from '../SettingsForm.svelte';
  import EpgPublish from './EpgPublish.svelte';

  let {
    api,
    routeId,
    statuses,
    shared,
    report,
  }: {
    api: BodyApi;
    /** The id in the address, or `+new`. */
    routeId: string;
    statuses: EpgSourceStatus[] | null;
    /** State that outlives the page being drawn again after a save. */
    shared: { created: boolean };
    /** Tells the page what the source is called now (a rename or a new id changes the address after saving). */
    report: (id: string | null) => void;
  } = $props();

  const uid = $props.id();
  // svelte-ignore state_referenced_locally
  const isNew = routeId === EPG_NEW;

  // ---- the draft ---------------------------------------------------------------------------

  const epg = (): Row => (api.draft.epg ??= {});
  const sources = (): Row[] => (epg().sources ??= []);
  const exports = (): Row[] => (epg().exports ??= []);
  /** Read-only view for $derived and templates: never creates the list (writing there is forbidden). */
  const exportsView = (): Row[] => api.draft.epg?.exports ?? [];

  let index = $state(-1);
  /** The exports this page keeps in step when the source is renamed. */
  const owned = new WeakSet<object>();

  untrack(() => {
    if (isNew) {
      if (!shared.created) {
        shared.created = true;
        const list = sources();
        list.push({ id: newSourceId(list.map((s) => String(s.id))), type: 'xmltv' });
        index = list.length - 1;
      }
    } else {
      index = sources().findIndex((s) => s.id === routeId);
      if (index >= 0) for (const e of exports()) if (!exportReadsAll(e) && exportUses(e, routeId)) owned.add(e);
    }
  });

  const src = $derived<Row | undefined>(index >= 0 ? api.draft.epg?.sources?.[index] : undefined);
  const id = $derived<string>(src ? String(src.id ?? '') : '');
  const kind = $derived<SourceKind>(src ? sourceKind(src) : 'xmltv');

  $effect(() => report(src ? id : null));

  // A renamed source: the exports published from it follow, so they stay with this page.
  let previous = untrack(() => (src ? String(src.id ?? '') : ''));
  $effect(() => {
    const now = src ? String(src.id ?? '') : previous;
    untrack(() => {
      if (now !== previous) {
        for (const e of exports()) if (owned.has(e)) renameInExport(e, previous, now);
        previous = now;
      }
    });
  });

  const members = $derived(src ? exportsView().filter((e) => exportUses(e, id)) : []);
  const others = $derived(exportsView().filter((e) => !exportUses(e, id)));

  // ---- schema nodes ------------------------------------------------------------------------

  const sourceProps = $derived.by((): Record<string, Node> => {
    const list = api.nodeAt('epg.sources');
    const item = list ? api.model.shape(list).item : undefined;
    return item ? (api.model.shape(item).node.properties ?? {}) : {};
  });
  const sp = (key: string): Node => sourceProps[key];
  const spath = (key: string) => `epg.sources[${index}].${key}`;

  // ---- the guide source --------------------------------------------------------------------

  // The settings each type of source owns; switching type drops the ones the new type does not use.
  const OWN: Record<SourceKind, string[]> = {
    xmltv: ['url', 'path', 'refresh_s', 'timeout_s', 'timezone'],
    eit: ['stream', 'adapter', 'input', 'services', 'tables', 'days', 'schedule'],
    hook: ['hook', 'refresh_s', 'params'],
  };

  function setKind(next: SourceKind) {
    if (!src || next === kind) return;
    for (const k of Object.values(OWN).flat()) if (!OWN[next].includes(k)) delete src[k];
    src.type = next;
  }

  /** The `epg_fetch` hooks there are, to pick from; none means the pointer to Settings, Hooks. */
  const fetchHooks = $derived(refOptions('epg-hooks', api.draft));

  /** Where an XMLTV source reads from: a URL or a file; where an EIT source reads from: a stream or an adapter. */
  let location = $state<'url' | 'file'>(untrack(() => (src?.path ? 'file' : 'url')));
  let origin = $state<'stream' | 'adapter'>(untrack(() => (src?.adapter ? 'adapter' : 'stream')));
  function setLocation(next: 'url' | 'file') {
    location = next;
    if (src) delete src[next === 'url' ? 'path' : 'url'];
  }
  function setOrigin(next: 'stream' | 'adapter') {
    origin = next;
    if (src) {
      delete src[next === 'stream' ? 'adapter' : 'stream'];
      if (next === 'adapter') delete src.input;
    }
  }

  const allServices = $derived(!Array.isArray(src?.services));
  const streamLabel = $derived.by(() => {
    const s = src && typeof src.stream === 'string' ? src.stream : '';
    return s ? live.streamConfig[s]?.name || s : '';
  });

  const sentence = $derived(src ? guideSentence(src, (s) => live.streamConfig[s]?.name || undefined) : '');

  // ---- live status -------------------------------------------------------------------------

  const status = $derived(statuses?.find((s) => s.id === (isNew ? '' : routeId)));
  let now = $state(Date.now());
  $effect(() => {
    const t = window.setInterval(() => (now = Date.now()), 1000);
    return () => window.clearInterval(t);
  });
  const say = $derived(statusText(status, (t) => ago(t, now)));
  let refreshing = $state(false);
  async function refresh() {
    refreshing = true;
    try {
      await http.post(`/epg/sources/${encodeURIComponent(routeId)}/refresh`);
      toasts.show('ok', 'Refreshing the guide.');
    } catch (e) {
      toasts.show('bad', `Not refreshed. ${errorText(e)}`);
    } finally {
      refreshing = false;
    }
  }
  const mark = $derived(!status ? 'off' : status.state === 'ok' ? 'onair' : status.state === 'pending' ? 'starting' : 'error');

  // ---- the exports -------------------------------------------------------------------------

  function addPublish() {
    const list = exports();
    const made = newExport(id, list.map((e) => String(e.id)));
    list.push(made);
    owned.add(list[list.length - 1]);
  }
  function usePublish(e: Row) {
    if (!Array.isArray(e.sources)) e.sources = [];
    e.sources.push(id);
    owned.add(e);
  }
  function removePublish(e: Row) {
    const list = exports();
    list.splice(list.indexOf(e), 1);
  }
  function detach(e: Row) {
    const rest = withoutSource(e, id);
    if (rest === null) removePublish(e);
    else e.sources = rest;
  }

  // ---- removing the source -----------------------------------------------------------------

  const users = $derived(
    isNew
      ? []
      : Object.entries(live.streamConfig)
          .filter(([, c]) => (c.epg as { source?: unknown } | undefined)?.source === routeId)
          .map(([sid]) => sid),
  );
  function removeSource() {
    if (!src) return;
    for (const e of [...exports()]) {
      if (!exportUses(e, id) || exportReadsAll(e)) continue;
      detach(e);
    }
    sources().splice(index, 1);
    index = -1;
    api.review();
  }

  const published = $derived(members.length);

  /** How many of the "More options" settings of the guide source hold a value. */
  const moreSet = $derived(
    src ? (kind === 'eit' ? ['tables', 'days', 'schedule', 'id_map'] : kind === 'hook' ? ['id_map'] : ['refresh_s', 'timeout_s', 'timezone', 'id_map']).filter((k) => hasValue(src[k])).length : 0,
  );
</script>

<nav class="crumbs" aria-label="Breadcrumb">
  <a href={settingsHref('epg')}><Icon name="back" size={14} /> EPG</a>
  <span aria-hidden="true">/</span>
  <span aria-current="page">{isNew ? 'New guide source' : routeId}</span>
</nav>

{#if !src}
  <section class="gone">
    <h2>{isNew ? 'Nothing to add here any more' : 'This guide source does not exist'}</h2>
    <p>{isNew ? 'The new source was saved or dropped.' : `There is no guide source called ${routeId}. It may have been removed or renamed.`}</p>
    <a class="btn" href={settingsHref('epg')}>Back to the guide sources</a>
  </section>
{:else}
  <header class="head">
    <h2>{isNew ? 'New guide source' : streamLabel || routeId}</h2>
    <p class="sentence">{sentence}</p>
  </header>

  <div class="fs-list">
    <FormSection
      title="Where the guide comes from"
      intro="The programme guide gammity reads: from the broadcast itself, or from an XMLTV file somebody else makes."
      moreChanged={moreSet}
      moreKey="epg-source"
    >
      {#snippet aside()}
        {#if !isNew}
          <div class="live" role="status" aria-label="Status of this guide source">
            <StatusMark status={mark} word={false} />
            <div>
              <div class="strong">{say.main}{#if status && status.state === 'ok' && say.detail}{' · ' + say.detail}{/if}</div>
              {#if status && status.state === 'error' && say.detail}<div class="bad">{say.detail}</div>{/if}
              {#if status?.eit}
                <div>{int(status.eit.schedule_complete)} of {int(status.eit.services)} services have a complete schedule</div>
              {/if}
              {#if status && live.canEditConfig}
                <button type="button" class="btn small" disabled={refreshing || status.refreshing} onclick={refresh}>Refresh now</button>
              {/if}
            </div>
          </div>
        {/if}
      {/snippet}

      <div class="fs-grid">
        <div data-setting={spath('id')}>
          <Field
            node={sp('id')}
            bind:value={src.id}
            path={spath('id')}
            label="Name of this guide source"
            required
            help="A short name with lowercase letters, digits, - and _. Streams and published files that use it follow when you rename it."
          />
        </div>
        <div class="f" data-setting={spath('type')}>
          <label class="lbl" for="{uid}-type">Type</label>
          <select id="{uid}-type" class="field" disabled={!api.editable} value={kind} onchange={(e) => setKind(e.currentTarget.value as SourceKind)}>
            <option value="eit">From the broadcast (EIT)</option>
            <option value="xmltv">From an XMLTV URL or file</option>
            <option value="hook">From a hook</option>
          </select>
          <p class="hint">
            {kind === 'eit'
              ? "Reads the programme information that is part of a stream's own signal."
              : kind === 'hook'
                ? 'Asks a hook for the guide every now and then. The hook answers with gammity EPG JSON.'
                : 'Downloads or reads an XMLTV document and refreshes it now and then.'}
          </p>
        </div>

        {#if kind === 'eit'}
          <div class="f" data-setting={spath(origin)}>
            <span class="lbl">Read the signal of</span>
            <div class="seg" role="group" aria-label="Read the signal of">
              <button type="button" disabled={!api.editable} aria-pressed={origin === 'stream'} onclick={() => setOrigin('stream')}>A stream</button>
              <button type="button" disabled={!api.editable} aria-pressed={origin === 'adapter'} onclick={() => setOrigin('adapter')}>A DVB adapter</button>
            </div>
          </div>
          {#if origin === 'stream'}
            <div data-setting={spath('stream')}>
              <Field node={sp('stream')} bind:value={src.stream} path={spath('stream')} label="Stream" required help="The stream whose signal carries the guide." />
            </div>
            <div data-setting={spath('input')}>
              <Field
                node={sp('input')}
                bind:value={src.input}
                path={spath('input')}
                label="Input of that stream"
                help="Empty: the input that is on air, followed when the stream switches."
              />
            </div>
          {:else}
            <div class="fs-wide" data-setting={spath('adapter')}>
              <Field
                node={sp('adapter')}
                bind:value={src.adapter}
                path={spath('adapter')}
                label="DVB adapter"
                required
                help="Reads the guide of every service on the transponder this adapter is tuned to, without tuning to the whole stream."
              />
            </div>
          {/if}
          <div class="f fs-wide" data-setting={spath('services')}>
            <span class="lbl">Services</span>
            <div class="seg" role="group" aria-label="Services">
              <button type="button" disabled={!api.editable} aria-pressed={allServices} onclick={() => delete src.services}>All services</button>
              <button type="button" disabled={!api.editable} aria-pressed={!allServices} onclick={() => (src.services = [])}>Only these service ids</button>
            </div>
            {#if !allServices}
              <TagList bind:items={src.services} id="{uid}-svc" label="Service ids" numeric placeholder="Add a service id" disabled={!api.editable} />
            {/if}
            <p class="hint">A service id is the number of one channel in the stream, for example 26090.</p>
          </div>
        {:else if kind === 'hook'}
          {#if fetchHooks.length === 0 && !src.hook}
            <p class="hint fs-wide">No hook delivers a guide yet. Add one in <a href={settingsHref('hooks')}>Settings, Hooks</a>.</p>
          {:else}
            <div class="fs-wide" data-setting={spath('hook')}>
              <Field node={sp('hook')} bind:value={src.hook} path={spath('hook')} label="Get the guide from" required help="The hook that delivers the guide. Hooks are made in Settings, Hooks." />
            </div>
          {/if}
          <div data-setting={spath('refresh_s')}>
            <Field node={sp('refresh_s')} bind:value={src.refresh_s} path={spath('refresh_s')} label="Ask again every (seconds)" help="How often the hook is asked for the guide. Empty: every 6 hours (21600)." />
          </div>
          <div class="fs-wide" data-setting={spath('params')}>
            <Field node={sp('params')} bind:value={src.params} path={spath('params')} label="Values sent to the hook" help="Sent with every call, for example a region. Shown in the dashboard: no credentials here." />
          </div>
        {:else}
          <div class="f fs-wide" data-setting={spath(location)}>
            <span class="lbl">Read it from</span>
            <div class="seg" role="group" aria-label="Read it from">
              <button type="button" disabled={!api.editable} aria-pressed={location === 'url'} onclick={() => setLocation('url')}>A URL</button>
              <button type="button" disabled={!api.editable} aria-pressed={location === 'file'} onclick={() => setLocation('file')}>A file on this server</button>
            </div>
          </div>
          <div class="fs-wide" data-setting={spath(location === 'url' ? 'url' : 'path')}>
            {#if location === 'url'}
              <Field node={sp('url')} bind:value={src.url} path={spath('url')} label="XMLTV URL" help="An http or https address of an XMLTV document, plain or gzip." />
            {:else}
              <Field node={sp('path')} bind:value={src.path} path={spath('path')} label="XMLTV file" help="The full path of an XMLTV file on this server." />
            {/if}
          </div>
        {/if}
      </div>

      {#snippet more()}
        <div class="fs-grid">
          {#if kind === 'eit'}
            <div data-setting={spath('tables')}>
              <Field
                node={sp('tables')}
                bind:value={src.tables}
                path={spath('tables')}
                label="Which tables to read"
                help="actual: this stream only. other: what it says about other streams. both: all (default)."
              />
            </div>
            <div data-setting={spath('days')}>
              <Field node={sp('days')} bind:value={src.days} path={spath('days')} label="Days to keep" help="How many days ahead of programmes to keep, 1 to 14. Empty: 7." />
            </div>
            <div data-setting={spath('schedule')}>
              <Field
                node={sp('schedule')}
                bind:value={src.schedule}
                path={spath('schedule')}
                label="Also read the schedule"
                help="Off reads only what is on now and next. Empty: on."
              />
            </div>
          {:else if kind === 'xmltv'}
            <div data-setting={spath('refresh_s')}>
              <Field
                node={sp('refresh_s')}
                bind:value={src.refresh_s}
                path={spath('refresh_s')}
                label="Refresh every (seconds)"
                help="How often the document is read again. Empty: every 6 hours (21600)."
              />
            </div>
            <div data-setting={spath('timeout_s')}>
              <Field node={sp('timeout_s')} bind:value={src.timeout_s} path={spath('timeout_s')} label="Give up a download after (seconds)" help="Empty: 60." />
            </div>
            <div data-setting={spath('timezone')}>
              <Field
                node={sp('timezone')}
                bind:value={src.timezone}
                path={spath('timezone')}
                label="Time zone of the times"
                help="Only for documents whose times have no offset, for example Europe/Amsterdam. Empty: UTC."
              />
            </div>
          {/if}
          <div class="fs-wide" data-setting={spath('id_map')}>
            <Field
              node={sp('id_map')}
              bind:value={src.id_map}
              path={spath('id_map')}
              label="Rename channel ids"
              help="Replaces channel ids as this source is read, old id on the left, new id on the right. It applies to every file this source is published in."
            />
          </div>
        </div>
      {/snippet}
    </FormSection>

    <FormSection
      title="Where it is published"
      intro="What gammity makes of this guide: an XMLTV file on disk and/or a link other players can fetch. This is the result, not a source."
    >
      {#each members as e (e)}
        {@const i = exportsView().indexOf(e)}
        <EpgPublish {api} exp={e} index={i} sourceId={id} onremove={() => removePublish(e)} ondetach={() => detach(e)} />
      {:else}
        <p class="none">Not published. Add an XMLTV file or a link to make this guide available to other players.</p>
      {/each}

      {#if api.editable}
        <div class="acts">
          <button type="button" class="btn" onclick={addPublish}><Icon name="plus" size={15} /> {published === 0 ? 'Publish this guide' : 'Add another file or link'}</button>
          {#if others.filter((e) => !exportReadsAll(e)).length > 0}
            <label class="join">
              <span class="t-small">or add this guide to an existing file</span>
              <select
                class="field compact"
                aria-label="Add this guide to an existing published file"
                onchange={(ev) => {
                  const e = others.find((o) => o.id === ev.currentTarget.value);
                  if (e) usePublish(e);
                  ev.currentTarget.value = '';
                }}
              >
                <option value="">Choose a file</option>
                {#each others.filter((e) => !exportReadsAll(e)) as e (e.id)}
                  <option value={e.id}>{publishedAs(e)} ({e.id})</option>
                {/each}
              </select>
            </label>
          {/if}
        </div>
      {/if}
    </FormSection>

    {#if !isNew && api.editable}
      <FormSection
        title="Remove this guide source"
        intro="Removes the source{members.length > 0 ? ' and the files and links that only publish it' : ''}. You review the change before it is saved."
      >
        {#if users.length > 0}
          <p class="warn" role="note">
            Used by {users.length === 1 ? 'stream' : 'streams'}
            {#each users as sid, i (sid)}{i > 0 ? ', ' : ' '}<a href={streamHref(sid)}>{live.streamConfig[sid]?.name || sid}</a>{/each}. Point
            {users.length === 1 ? 'it' : 'them'} at another guide first.
          </p>
        {/if}
        <div class="acts">
          <ConfirmButton danger label="Remove guide source" confirmText="Remove it?" disabled={users.length > 0} onconfirm={removeSource} />
        </div>
      </FormSection>
    {/if}
  </div>
{/if}

<style>
  .crumbs {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .crumbs a {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--navy);
    text-decoration: none;
    font-weight: 500;
  }
  .crumbs a:hover {
    text-decoration: underline;
  }
  .head h2 {
    margin: 0;
    font-size: var(--t-figure);
    line-height: 26px;
    font-weight: 600;
  }
  .sentence {
    margin: 2px 0 0;
    color: var(--ink-2);
  }
  .live {
    display: flex;
    align-items: flex-start;
    gap: var(--s-2);
  }
  .live > :global(svg) {
    margin-top: 4px;
  }
  .live > div {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-1);
  }
  .strong {
    font-weight: 500;
    color: var(--ink);
  }
  .bad {
    color: var(--alarm);
    max-width: 52ch;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    min-width: 0;
  }
  .lbl {
    font-size: var(--t-body);
    line-height: 20px;
    font-weight: 500;
    color: var(--ink);
  }
  .hint {
    margin: 4px 0 0;
    color: var(--ink-3);
    font-size: var(--t-meta);
  }
  .f .seg {
    align-self: flex-start;
  }
  .none {
    margin: 0;
    color: var(--ink-2);
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-3);
  }
  .join {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
  }
  .warn {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    background: var(--warn-tint);
    border-radius: var(--r-control);
  }
  .gone {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-3);
    padding: var(--s-5) 0;
  }
  .gone h2,
  .gone p {
    margin: 0;
  }
</style>
