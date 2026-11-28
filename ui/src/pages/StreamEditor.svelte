<script lang="ts">
  import { scrollfade } from '../lib/scrollfade';
  // Create or edit one stream with a form drawn from the config schema. Saving sends the revision
  // the form was loaded at (If-Match): when the config moved on meanwhile the server answers 409
  // and the page offers to re-apply the edits on the latest version, or to overwrite after a
  // confirmation. Problems from the server (422) appear at their fields.
  import { onMount } from 'svelte';
  import type { EpgChannelInfo, EpgSourceStatus, StreamStatus, StreamWrite, ConfigView } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import { streamHref } from '../lib/router.svelte';
  import { takePrefill } from '../lib/prefill';
  import { serviceTypeLabel } from '../lib/adapters';
  import type { AdapterDetail } from '../lib/api-types';
  import { loadSchema, prune, streamRelative, validate, type Issue, type Node, type SchemaModel } from '../lib/schema';
  import { STREAM_TABS, clearStoredSecrets, clone, mergeStream, tabOf, type StreamTabKey } from '../lib/streamedit';
  import { FormContext } from '../lib/form/context.svelte';
  import FormScope from '../lib/form/FormScope.svelte';
  import Field from '../lib/form/Field.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import { stableJson } from '../lib/streamedit';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import { shortRevision } from '../lib/format';

  let { mode, id = null, from = null }: { mode: 'new' | 'edit'; id?: string | null; from?: string | null } = $props();

  type Obj = Record<string, unknown>;

  let model = $state.raw<SchemaModel | null>(null);
  let ctx = $state.raw<FormContext | null>(null);
  let streamNode = $state.raw<Node | null>(null);
  let failure = $state<string | null>(null);
  let missing = $state(false);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let draft = $state<any>({});
  /** The pruned stream as it was loaded: what "changed" is measured against and merged from. */
  let baseObj = $state.raw<Obj>({});
  let revision = $state('');
  let seqAtLoad = $state(0);

  let tab = $state<StreamTabKey>('general');
  let attempted = $state(false);
  let saving = $state(false);
  let reviewing = $state(false);
  let serverIssues = $state.raw<Issue[]>([]);
  let general = $state<string | null>(null);
  let conflict = $state<{ revision: string | null } | null>(null);

  const sprops = $derived(model && streamNode ? (model.resolve(streamNode).node.properties ?? {}) : {});
  const editable = $derived(live.canEditConfig);

  const mine = $derived(model && streamNode ? (prune(model, streamNode, draft) as Obj | undefined) ?? {} : {});
  const dirty = $derived(JSON.stringify(mine) !== JSON.stringify(baseObj));
  /** The id was changed on an existing stream: a rename, which also updates what refers to it. */
  const renamed = $derived(mode === 'edit' && !!id && typeof mine.id === 'string' && mine.id !== id);
  const idIssues = $derived<Issue[]>(
    renamed && (live.streams.some((s) => s.id === mine.id) || live.muxes.some((m) => m.id === mine.id))
      ? [{ path: 'id', message: 'A stream or multiplex with this id already exists. Pick another id.' }]
      : [],
  );
  const clientIssues = $derived<Issue[]>(model && streamNode ? [...validate(model, streamNode, mine), ...idIssues] : idIssues);
  const shown = $derived<Issue[]>(attempted ? [...clientIssues, ...serverIssues] : serverIssues);

  $effect(() => {
    if (ctx) {
      ctx.issues = shown;
      ctx.readonly = !editable || saving;
    }
  });

  const changedElsewhere = $derived(
    live.configChange.seq > seqAtLoad &&
      live.configChange.revision !== revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  function counts(key: StreamTabKey): number {
    return shown.filter((i) => tabOf(i.path) === key).length;
  }

  async function freshRevision(): Promise<string> {
    return (await api.read<ConfigView>('/config')).revision;
  }

  async function load() {
    failure = null;
    missing = false;
    try {
      const m = await loadSchema();
      const node = m.def('Stream');
      if (!node) throw new Error('The config schema has no stream definition.');
      model = m;
      streamNode = node;
      const context = new FormContext(m);
      context.onWant = wantList;
      ctx = context;

      let data: Obj;
      if (mode === 'edit' && id) {
        const reply = await api.read<Obj>(`/streams/${encodeURIComponent(id)}`);
        data = reply.data;
        revision = reply.revision;
      } else if (from) {
        const reply = await api.read<Obj>(`/streams/${encodeURIComponent(from)}`);
        data = clearStoredSecrets(reply.data) as Obj;
        data.id = `${from}-copy`;
        if (typeof data.name === 'string') data.name = `${data.name} (copy)`;
        revision = reply.revision;
      } else {
        // A button on the adapter page can hand over a stream to start from (a DVB service).
        const start = takePrefill<Obj>('stream');
        data = start ?? { id: '', inputs: [{ type: 'udp', id: 'udp', address: '', port: 1234 }], outputs: [] };
        revision = (await api.read<ConfigView>('/config')).revision;
      }
      draft = clone(data);
      // A new stream starts "dirty": nothing is saved yet. An existing one is measured against the load.
      baseObj = mode === 'edit' ? ((prune(m, node, clone(data)) as Obj | undefined) ?? {}) : {};
      seqAtLoad = live.configChange.seq;
      attempted = false;
      serverIssues = [];
      general = null;
      conflict = null;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'stream_not_found') missing = true;
      else failure = errorText(e);
    }
  }

  onMount(() => {
    void load();
    // Messages sit above the sticky save bar instead of covering its buttons.
    document.documentElement.style.setProperty('--toast-bottom', '84px');
    const warn = (e: BeforeUnloadEvent) => {
      if (dirty && mode === 'edit') e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => {
      window.removeEventListener('beforeunload', warn);
      document.documentElement.style.removeProperty('--toast-bottom');
    };
  });

  // ---- suggestions -------------------------------------------------------------------------

  let sources = $state.raw<EpgSourceStatus[]>([]);
  let channels = $state.raw<EpgChannelInfo[]>([]);
  let pids = $state.raw<string[]>([]);
  let sourcesLoaded = false;

  async function wantList(name: string) {
    if (name === 'epg-sources' && !sourcesLoaded) {
      sourcesLoaded = true;
      try {
        sources = await api.get<EpgSourceStatus[]>('/epg/sources');
      } catch {
        sourcesLoaded = false;
      }
    }
  }

  const epgSource = $derived<string>(draft?.epg?.source ?? '');
  $effect(() => {
    const source = epgSource;
    if (tab !== 'epg' || source === '') {
      channels = [];
      return;
    }
    const handle = window.setTimeout(async () => {
      try {
        channels = await api.get<EpgChannelInfo[]>(`/epg/channels?source=${encodeURIComponent(source)}&limit=300`);
      } catch {
        channels = [];
      }
    }, 250);
    return () => window.clearTimeout(handle);
  });

  $effect(() => {
    if (tab === 'epg') void wantList('epg-sources');
  });

  $effect(() => {
    if (tab !== 'processing' || mode !== 'edit' || !id || pids.length > 0) return;
    api
      .get<StreamStatus>(`/streams/${encodeURIComponent(id)}/status`)
      .then((s) => {
        pids = s.output_analyzer.pids.map((p) => String(p.pid));
        if (ctx) ctx.lists = { ...ctx.lists, pids };
      })
      .catch(() => undefined);
  });

  // DVB inputs: the adapters of the config and the services each one currently sees.
  const adapterIds = $derived<string[]>(
    (((live.configRaw as { adapters?: { id: string }[] } | null)?.adapters ?? []) as { id: string }[]).map((a) => a.id),
  );
  let services = $state.raw<{ pnr: number; label: string }[]>([]);
  // A string, so typing in other fields does not make the effect below run again.
  const dvbKey = $derived(
    [...new Set(((draft?.inputs ?? []) as { type?: string; adapter?: string }[]).filter((i) => i?.type === 'dvb' && i.adapter).map((i) => i.adapter as string))].join(','),
  );
  $effect(() => {
    const wanted = dvbKey.split(',').filter((a) => a !== '' && adapterIds.includes(a));
    if (tab !== 'inputs' || wanted.length === 0) {
      services = [];
      return;
    }
    let live_ = true;
    Promise.all(
      wanted.map((a) =>
        api
          .get<AdapterDetail>(`/adapters/${encodeURIComponent(a)}`)
          .then((d) => d.services.services.map((s) => ({ pnr: s.pnr, label: `${a}: ${s.name ?? 'Service'} (${serviceTypeLabel(s.service_type)})` })))
          .catch(() => []),
      ),
    ).then((lists) => {
      if (live_) services = lists.flat();
    });
    return () => {
      live_ = false;
    };
  });

  const backends = $derived<string[]>(
    (((live.configRaw as { auth?: { backends?: { id: string }[] } } | null)?.auth?.backends ?? []) as { id: string }[]).map((b) => b.id),
  );

  // ---- saving ------------------------------------------------------------------------------

  function openFirstProblem(issues: Issue[]) {
    if (issues.length > 0) tab = tabOf(issues[0].path);
  }

  /** Editing an existing stream asks first: the diff and what saving does to the running channels. */
  function review() {
    if (mode === 'new') {
      void save();
      return;
    }
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the stream can be saved.');
      return;
    }
    reviewing = true;
  }

  async function save(overwrite = false) {
    if (!model || !streamNode || !editable) return;
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the stream can be saved.');
      return;
    }
    saving = true;
    serverIssues = [];
    try {
      const rev = overwrite ? await freshRevision() : revision;
      let reply: { data: StreamWrite };
      if (mode === 'new') {
        reply = await api.change<StreamWrite>('POST', '/streams', rev, mine);
      } else if (renamed) {
        // Other edits are saved under the old id first; then the rename moves the stream and
        // updates what refers to it (multiplexes, other streams, EPG mappings) in one change.
        const oldId = id ?? '';
        const rest = { ...mine, id: oldId };
        let at = rev;
        if (stableJson(rest) !== stableJson({ ...baseObj, id: oldId })) {
          const put = await api.change<StreamWrite>('PUT', `/streams/${encodeURIComponent(oldId)}`, at, rest);
          at = put.data.revision;
          baseObj = { ...baseObj, ...rest, id: baseObj.id };
          revision = at;
        }
        reply = await api.change<StreamWrite>('POST', `/streams/${encodeURIComponent(oldId)}/rename`, at, { id: mine.id });
      } else {
        reply = await api.change<StreamWrite>('PUT', `/streams/${encodeURIComponent(id ?? '')}`, rev, mine);
      }
      const newId = reply.data.id ?? (mine.id as string);
      toasts.show('ok', mode === 'new' ? `Stream ${newId} created.` : renamed ? `Stream renamed to ${newId}.` : `Stream ${newId} saved.`);
      baseObj = mine;
      revision = reply.data.revision;
      window.location.hash = streamHref(newId);
    } catch (e) {
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') {
          conflict = { revision: e.revision };
        } else if (renamed && (e.status === 404 || e.status === 405) && e.code !== 'stream_not_found') {
          general = 'This server cannot rename a stream yet. Nothing was renamed.';
        } else if (e.code === 'stream_exists') {
          serverIssues = [{ path: 'id', message: 'A stream with this id already exists. Pick another id.' }];
          tab = 'general';
        } else if (e.code === 'config_invalid' || e.status === 422) {
          serverIssues = e.details.map((d) => ({ path: streamRelative(d.path), message: d.message }));
          if (serverIssues.length === 0) general = e.message;
          openFirstProblem(serverIssues);
        } else if (e.code === 'config_read_only') {
          general = 'The configuration is read-only on this server. Nothing was saved.';
        } else if (e.code === 'stream_not_found') {
          missing = true;
        } else {
          general = e.message;
        }
      } else general = errorText(e);
    } finally {
      saving = false;
      reviewing = false;
    }
  }

  /** Reloads the latest stored version and puts the edits on top of it. */
  async function reapply() {
    if (!model || !streamNode) return;
    try {
      if (mode === 'new') {
        revision = await freshRevision();
        conflict = null;
        toasts.show('info', 'Reloaded the config. Your stream is unchanged; save again.');
        return;
      }
      const reply = await api.read<Obj>(`/streams/${encodeURIComponent(id ?? '')}`);
      const theirs = (prune(model, streamNode, clone(reply.data)) as Obj | undefined) ?? {};
      const merged = mergeStream(baseObj, mine, theirs);
      draft = clone(merged.value);
      baseObj = theirs;
      revision = reply.revision;
      seqAtLoad = live.configChange.seq;
      conflict = null;
      const parts: string[] = [];
      if (merged.theirs.length > 0) parts.push(`took the latest ${merged.theirs.join(', ')}`);
      if (merged.mine.length > 0) parts.push(`kept your ${merged.mine.join(', ')}`);
      if (merged.clashes.length > 0) parts.push(`both changed ${merged.clashes.join(', ')}: yours were kept`);
      toasts.show(
        merged.clashes.length > 0 ? 'warn' : 'ok',
        `Reloaded revision ${shortRevision(reply.revision)}${parts.length > 0 ? `. ${parts.join('; ')}` : ''}. Check the form and save again.`,
        10000,
      );
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'stream_not_found') {
        conflict = null;
        missing = true;
      } else toasts.show('bad', `Could not reload: ${errorText(e)}`);
    }
  }

  function discardAndReload() {
    void load();
  }

  const title = $derived(mode === 'new' ? (from ? `Duplicate ${from}` : 'New stream') : `Edit ${draft?.name || id}`);
  const back = $derived(mode === 'edit' && id ? streamHref(id) : '#/streams');
</script>

{#snippet crumb()}
  <a class="back" href={back}><Icon name="back" size={15} /> {mode === 'edit' ? 'Back to the stream' : 'Back to the streams'}</a>
{/snippet}

<PageHeader {title} context={mode === 'new' ? 'Add a stream to the config file.' : 'Changes are written to the config file and applied to this stream only.'} {crumb} />

<div class="pg">
  <ReadOnlyNote />

  {#if failure}
    <div class="panel alert">Could not open the editor: {failure}</div>
  {:else if missing}
    <div class="panel alert">
      <strong>This stream is not in the config.</strong>
      It may have been removed. <a href="#/streams">Go to the stream list</a>.
    </div>
  {:else if !model || !ctx}
    <div class="panel alert muted" aria-busy="true">Loading the editor.</div>
  {:else}
    {#if changedElsewhere && !conflict}
      <div class="banner" role="status">
        <Icon name="warn" size={16} />
        <span><strong>The configuration changed.</strong> Reload to see the latest version.</span>
        {#if dirty}
          <ConfirmButton small label="Reload" confirmText="Discard your edits and reload?" onconfirm={discardAndReload} />
        {:else}
          <button type="button" class="btn small" onclick={discardAndReload}>Reload</button>
        {/if}
      </div>
    {/if}

    {#if conflict}
      <div class="panel conflict" role="alert">
        <h2>The configuration changed since you opened this form</h2>
        <p>
          Someone else saved a change{conflict.revision ? ` (revision ${shortRevision(conflict.revision)})` : ''}, or the file was edited on disk.
          Nothing was saved.
        </p>
        <div class="acts">
          <button type="button" class="btn primary" onclick={reapply}>Reload and re-apply</button>
          <ConfirmButton
            label="Overwrite anyway"
            confirmText="Replace the latest version with yours?"
            danger
            busy={saving}
            onconfirm={() => save(true)}
          />
          <button type="button" class="btn" onclick={() => (conflict = null)}>Keep editing</button>
        </div>
        <p class="t-small">
          Reload and re-apply loads the latest version and keeps the settings you changed. Overwrite anyway saves your form as it is.
        </p>
      </div>
    {/if}

    {#if general}
      <div class="panel alert" role="alert">{general}</div>
    {/if}

    {#if shown.length > 0 && attempted}
      <div class="panel problems" role="alert">
        <strong>{shown.length} {shown.length === 1 ? 'problem' : 'problems'} to fix</strong>
        <ul>
          {#each shown.slice(0, 8) as issue, i (i)}
            <li>
              <button type="button" class="link" onclick={() => (tab = tabOf(issue.path))}>
                <code class="mono">{issue.path || 'stream'}</code>
              </button>
              {issue.message}
            </li>
          {/each}
          {#if shown.length > 8}<li class="t-small">and {shown.length - 8} more.</li>{/if}
        </ul>
      </div>
    {/if}

    <div class="tabs hscroll" use:scrollfade role="tablist" aria-label="Sections">
      {#each STREAM_TABS as t (t.key)}
        {@const n = counts(t.key)}
        <button
          type="button"
          role="tab"
          id="tab-{t.key}"
          aria-selected={tab === t.key}
          aria-controls="panel-{t.key}"
          class:active={tab === t.key}
          onclick={() => (tab = t.key)}
        >
          {t.label}
          {#if n > 0}<span class="n" aria-label="{n} problems">{n}</span>{/if}
        </button>
      {/each}
    </div>

    <datalist id="epg-sources">
      {#each sources as s (s.id)}<option value={s.id}>{s.kind}, {s.channels} channels</option>{/each}
    </datalist>
    <datalist id="epg-channels">
      {#each channels as c (c.id)}<option value={c.id}>{c.names[0]?.text ?? ''}</option>{/each}
    </datalist>
    <datalist id="dvb-adapters">
      {#each adapterIds as a (a)}<option value={a}></option>{/each}
    </datalist>
    <datalist id="dvb-pnrs">
      {#each services as sv, i (i)}<option value={sv.pnr}>{sv.label}</option>{/each}
    </datalist>
    <datalist id="auth-backends">
      {#each backends as b (b)}<option value={b}></option>{/each}
    </datalist>

    <form
      class="panel body"
      novalidate
      onsubmit={(e) => {
        e.preventDefault();
        review();
      }}
    >
      {#key ctx}
      <FormScope {ctx}>
        <div role="tabpanel" id="panel-{tab}" aria-labelledby="tab-{tab}" class="sec">
          {#if tab === 'general'}
            <div class="fgrid">
              <Field node={sprops.id} bind:value={draft.id} path="id" required />
              <Field node={sprops.name} bind:value={draft.name} path="name" />
              <Field node={sprops.description} bind:value={draft.description} path="description" />
              <Field node={sprops.tags} bind:value={draft.tags} path="tags" />
              <Field node={sprops.enabled} bind:value={draft.enabled} path="enabled" label="Enabled (the stream runs)" />
            </div>
            <Field node={sprops.on_demand} bind:value={draft.on_demand} path="on_demand" label="Start only while someone is watching" />
          {:else if tab === 'inputs'}
            <p class="intro">Inputs are tried by priority. The first one that is healthy goes on air; the others wait as backups.</p>
            <Field node={sprops.inputs} bind:value={draft.inputs} path="inputs" label="Inputs" required />
          {:else if tab === 'failover'}
            <p class="intro">Leave a setting empty to use the global failover settings. Only what you set here overrides them.</p>
            <Field node={sprops.backup} bind:value={draft.backup} path="backup" bare />
          {:else if tab === 'processing'}
            <p class="intro">What happens to the transport stream between the input and the outputs.</p>
            <Field node={sprops.processing} bind:value={draft.processing} path="processing" bare />
          {:else if tab === 'epg'}
            <p class="intro">Pick the EPG source and channel to send as EIT, and the XMLTV id to export it under.</p>
            <Field node={sprops.epg} bind:value={draft.epg} path="epg" label="Use EPG for this stream" />
          {:else if tab === 'outputs'}
            <Field node={sprops.outputs} bind:value={draft.outputs} path="outputs" label="Outputs" />
          {:else if tab === 'scramble'}
            <p class="intro">Scramble this stream with one or more CA systems from <code>cas[]</code>. Every output of the stream is scrambled, so HLS, DASH and preview outputs are not possible while this is set.</p>
            <Field node={sprops.scramble} bind:value={draft.scramble} path="scramble" label="Simulcrypt scrambling" />
          {:else if tab === 'access'}
            <p class="intro">Who may watch this stream. Without an override the global access policy applies.</p>
            <Field node={sprops.play} bind:value={draft.play} path="play" label="Override the access policy for this stream" />
          {/if}
        </div>
      </FormScope>
      {/key}

      <footer class="bar">
        <span class="t-small">
          {#if saving}Saving.{:else if dirty}You have unsaved changes.{:else if mode === 'edit'}No changes.{/if}
        </span>
        <span class="sp"></span>
        <a class="btn" href={back}>Cancel</a>
        <button type="submit" class="btn primary" disabled={!editable || saving || (mode === 'edit' && !dirty)}>
          {saving ? 'Saving' : mode === 'new' ? 'Create stream' : 'Review changes'}
        </button>
      </footer>
    </form>
    <ReviewDialog
      bind:open={reviewing}
      before={stableJson(baseObj, 2)}
      after={stableJson(mine, 2)}
      planPath={renamed ? `/streams/${encodeURIComponent(id ?? '')}/rename/plan` : `/streams/${encodeURIComponent(id ?? '')}/plan`}
      planBody={() => (renamed ? { id: mine.id } : mine)}
      {saving}
      onconfirm={() => save()}
    >
      {#snippet note()}
        {#if renamed}
          <p class="renamed">
            <strong>{id} becomes {mine.id}.</strong> Viewers on the old address are disconnected and its play URLs stop working.
            The server updates multiplexes, other streams and EPG mappings that name this stream.
          </p>
        {/if}
      {/snippet}
    </ReviewDialog>
  {/if}
</div>

<style>
  .back {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--muted);
    text-decoration: none;
  }
  .back:hover {
    color: var(--accent);
  }
  .alert {
    padding: 14px 16px;
    color: var(--alarm);
  }
  .alert.muted {
    color: var(--muted);
  }
  .banner {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    padding: 9px 14px;
    border: 1px solid color-mix(in srgb, var(--caution) 55%, var(--line));
    border-radius: 8px;
    background: color-mix(in srgb, var(--caution) 10%, var(--surface));
    font-size: 14px;
  }
  .conflict {
    padding: 14px 18px;
    border-color: color-mix(in srgb, var(--caution) 60%, var(--line));
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .conflict h2 {
    font-size: 16px;
    font-weight: 600;
  }
  .conflict p {
    margin: 0;
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }
  .problems {
    padding: 12px 16px;
    border-color: color-mix(in srgb, var(--alarm) 55%, var(--line));
  }
  .problems ul {
    margin: 6px 0 0;
    padding-left: 18px;
    font-size: 13.5px;
  }
  .link {
    all: unset;
    cursor: pointer;
    color: var(--accent);
  }
  .link:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .tabs {
    display: flex;
    gap: 2px;
    border-bottom: 1px solid var(--line);
    overflow-x: auto;
    margin-bottom: -8px;
  }
  .tabs button {
    all: unset;
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 9px 14px 11px;
    cursor: pointer;
    color: var(--muted);
    font-size: 14.5px;
    font-weight: 500;
    white-space: nowrap;
  }
  .tabs button:hover {
    color: var(--ink);
  }
  .tabs button.active {
    color: var(--accent);
  }
  .tabs button.active::after {
    content: '';
    position: absolute;
    left: 8px;
    right: 8px;
    bottom: 0;
    height: 3px;
    border-radius: 3px 3px 0 0;
    background: var(--accent);
  }
  .tabs button:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
    border-radius: 4px;
  }
  .tabs .n {
    font-size: 12px;
    font-weight: 600;
    padding: 0 6px;
    border-radius: 9px;
    background: var(--alarm);
    color: var(--surface);
    line-height: 18px;
  }
  .body {
    display: flex;
    flex-direction: column;
  }
  .sec {
    padding: 18px 20px 22px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
  .intro {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
  .bar {
    position: sticky;
    bottom: 0;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 20px;
    border-top: 1px solid var(--line);
    background: var(--surface);
    border-radius: 0 0 8px 8px;
  }
  .sp {
    flex: 1;
  }
  .renamed {
    margin: 0;
    font-size: 14px;
  }
</style>
