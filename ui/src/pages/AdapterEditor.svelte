<script lang="ts">
  import { scrollfade } from '../lib/scrollfade';
  // Create or edit one DVB adapter with a form drawn from the config schema. The tuning is a union
  // keyed by the delivery system (`dvbs2`, `dvbt2`, ...); LNB and DiSEqC only exist for satellite
  // systems. Saving sends the revision the form was loaded at (If-Match): a 409 offers to re-apply
  // the edits on the latest version. A tuning change retunes the adapter in place; streams keep
  // running.
  import { onMount } from 'svelte';
  import type { AdapterDetail, AdapterDevice, AdapterWrite, ConfigView } from '../lib/api-types';
  import { devicePath, isSatellite, systemLabel } from '../lib/adapters';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { takePrefill } from '../lib/prefill';
  import { adapterHref } from '../lib/router.svelte';
  import { toasts } from '../lib/toast.svelte';
  import { adapterRelative, loadSchema, prune, validate, type Issue, type Node, type SchemaModel } from '../lib/schema';
  import { clone, mergeStream } from '../lib/streamedit';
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

  let { mode, id = null }: { mode: 'new' | 'edit'; id?: string | null } = $props();

  type Obj = Record<string, unknown>;
  type TabKey = 'general' | 'tuning' | 'reception' | 'descramble';

  const TABS: { key: TabKey; label: string }[] = [
    { key: 'general', label: 'General' },
    { key: 'tuning', label: 'Tuning' },
    { key: 'reception', label: 'Reception' },
    { key: 'descramble', label: 'Descrambling' },
  ];
  const TAB_OF: Record<string, TabKey> = {
    tune: 'tuning',
    lnb: 'tuning',
    diseqc: 'tuning',
    lock_timeout_s: 'reception',
    relock_grace_s: 'reception',
    pid_filter: 'reception',
    max_filters: 'reception',
    dvr_buffer_kb: 'reception',
    no_data_restart_s: 'reception',
    descramble: 'descramble',
    ci: 'descramble',
  };
  // An external CI adapter has one page: everything it needs sits on General.
  const tabOf = (path: string): TabKey => (draft?.type === 'ci' ? 'general' : (TAB_OF[path.split(/[.[]/)[0]] ?? 'general'));

  /** Starting tunings, so a new adapter shows the settings of its delivery system at once. */
  const START: Record<string, Obj> = {
    dvbs2: { system: 'dvbs2', frequency_mhz: 11778, polarization: 'v', symbol_rate: 27500 },
    dvbt2: { system: 'dvbt2', frequency_mhz: 498, bandwidth_mhz: 8 },
    dvbc: { system: 'dvbc', frequency_mhz: 346, symbol_rate: 6875 },
  };

  let model = $state.raw<SchemaModel | null>(null);
  let ctx = $state.raw<FormContext | null>(null);
  let adapterNode = $state.raw<Node | null>(null);
  let failure = $state<string | null>(null);
  let missing = $state(false);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let draft = $state<any>({});
  let baseObj = $state.raw<Obj>({});
  let revision = $state('');
  let seqAtLoad = $state(0);

  let tab = $state<TabKey>('general');
  let attempted = $state(false);
  let saving = $state(false);
  let reviewing = $state(false);
  let serverIssues = $state.raw<Issue[]>([]);
  let general = $state<string | null>(null);
  let conflict = $state<{ revision: string | null } | null>(null);
  let devices = $state.raw<AdapterDevice[]>([]);

  const aprops = $derived(model && adapterNode ? (model.resolve(adapterNode).node.properties ?? {}) : {});
  const editable = $derived(live.canEditConfig);
  const isCi = $derived(draft?.type === 'ci');
  const shownTabs = $derived(isCi ? TABS.slice(0, 1) : TABS);
  const satellite = $derived(isSatellite(draft?.tune?.system));
  $effect.pre(() => {
    if (draft?.type === 'ci' && !draft.ci) draft.ci = {};
  });
  const muxIds = $derived(live.muxes.map((m) => m.id));

  /** The form as it would be saved: pruned, and without LNB/DiSEqC for a non-satellite system. */
  const mine = $derived.by(() => {
    if (!model || !adapterNode) return {} as Obj;
    const out = ((prune(model, adapterNode, draft) as Obj | undefined) ?? {}) as Obj;
    if (!satellite) {
      delete out.lnb;
      delete out.diseqc;
    }
    // An external CI adapter has no tuner.
    if (draft?.type === 'ci') {
      delete out.tune;
      delete out.lnb;
      delete out.diseqc;
      delete out.descramble;
    }
    return out;
  });
  const dirty = $derived(JSON.stringify(mine) !== JSON.stringify(baseObj));
  const clientIssues = $derived(model && adapterNode ? validate(model, adapterNode, mine) : []);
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

  const counts = (key: TabKey) => shown.filter((i) => tabOf(i.path) === key).length;
  const freshRevision = async () => (await api.read<ConfigView>('/config')).revision;

  async function load() {
    failure = null;
    missing = false;
    try {
      const m = await loadSchema();
      const node = m.def('Adapter');
      if (!node) throw new Error('The config schema has no adapter definition.');
      model = m;
      adapterNode = node;
      ctx = new FormContext(m);
      void api
        .get<AdapterDevice[]>('/adapters/devices')
        .then((d) => (devices = d))
        .catch(() => undefined);

      let data: Obj;
      if (mode === 'edit' && id) {
        const reply = await api.read<AdapterDetail>(`/adapters/${encodeURIComponent(id)}`);
        data = reply.data.config as Obj;
        revision = reply.revision;
      } else {
        const hint = takePrefill<{ adapter: number; frontend: number; device_path?: string; system: string[] }>('adapter');
        const systems = (hint?.system ?? []).map((s) => (s.startsWith('dvbc') ? 'dvbc' : s));
        const first = ['dvbs2', 'dvbt2', 'dvbc'].find((s) => systems.includes(s)) ?? 'dvbt2';
        data = { id: '', tune: clone(START[first]) };
        if (hint) {
          data.adapter = hint.adapter;
          if (hint.frontend !== 0) data.frontend = hint.frontend;
          if (hint.device_path) data.device_path = hint.device_path;
        }
        revision = await freshRevision();
      }
      draft = clone(data);
      baseObj = mode === 'edit' ? ((prune(m, node, clone(data)) as Obj | undefined) ?? {}) : {};
      seqAtLoad = live.configChange.seq;
      attempted = false;
      serverIssues = [];
      general = null;
      conflict = null;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'adapter_not_found') missing = true;
      else failure = errorText(e);
    }
  }

  onMount(() => {
    void load();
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

  // ---- hardware --------------------------------------------------------------------------

  const deviceKey = $derived(`${draft?.adapter ?? 0}/${draft?.frontend ?? 0}`);
  const picked = $derived(devices.find((d) => `${d.adapter}/${d.frontend}` === deviceKey));

  function pickDevice(e: Event) {
    const value = (e.currentTarget as HTMLSelectElement).value;
    if (value === '') return;
    const d = devices.find((x) => `${x.adapter}/${x.frontend}` === value);
    if (!d) return;
    draft.adapter = d.adapter;
    draft.frontend = d.frontend === 0 ? undefined : d.frontend;
    draft.device_path = d.device_path ?? undefined;
  }

  // ---- saving ----------------------------------------------------------------------------

  function openFirstProblem(issues: Issue[]) {
    if (issues.length > 0) tab = tabOf(issues[0].path);
  }

  /** Editing an existing adapter asks first: the diff and what saving does to the running channels. */
  function review() {
    if (mode === 'new') {
      void save();
      return;
    }
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the adapter can be saved.');
      return;
    }
    reviewing = true;
  }

  async function save(overwrite = false) {
    if (!model || !adapterNode || !editable) return;
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the adapter can be saved.');
      return;
    }
    saving = true;
    serverIssues = [];
    try {
      const rev = overwrite ? await freshRevision() : revision;
      const reply =
        mode === 'new'
          ? await api.change<AdapterWrite>('POST', '/adapters', rev, mine)
          : await api.change<AdapterWrite>('PUT', `/adapters/${encodeURIComponent(id ?? '')}`, rev, mine);
      toasts.show('ok', mode === 'new' ? `Adapter ${reply.data.id} created.` : `Adapter ${reply.data.id} saved.`);
      baseObj = mine;
      revision = reply.data.revision;
      window.location.hash = adapterHref(reply.data.id);
    } catch (e) {
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') conflict = { revision: e.revision };
        else if (e.code === 'adapter_exists') {
          serverIssues = [{ path: 'id', message: 'An adapter with this id already exists. Pick another id.' }];
          tab = 'general';
        } else if (e.code === 'config_invalid' || e.status === 422) {
          serverIssues = e.details.map((d) => ({ path: adapterRelative(d.path), message: d.message }));
          if (serverIssues.length === 0) general = e.message;
          openFirstProblem(serverIssues);
        } else if (e.code === 'config_read_only') {
          general = 'The configuration is read-only on this server. Nothing was saved.';
        } else if (e.code === 'adapter_not_found') {
          missing = true;
        } else general = e.message;
      } else general = errorText(e);
    } finally {
      saving = false;
      reviewing = false;
    }
  }

  async function reapply() {
    if (!model || !adapterNode) return;
    try {
      if (mode === 'new') {
        revision = await freshRevision();
        conflict = null;
        toasts.show('info', 'Reloaded the config. Your adapter is unchanged; save again.');
        return;
      }
      const reply = await api.read<AdapterDetail>(`/adapters/${encodeURIComponent(id ?? '')}`);
      const theirs = (prune(model, adapterNode, clone(reply.data.config)) as Obj | undefined) ?? {};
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
      if (e instanceof ApiFailure && e.code === 'adapter_not_found') {
        conflict = null;
        missing = true;
      } else toasts.show('bad', `Could not reload: ${errorText(e)}`);
    }
  }

  const title = $derived(mode === 'new' ? 'New adapter' : `Edit ${draft?.name || id}`);
  const back = $derived(mode === 'edit' && id ? adapterHref(id) : '#/adapters');
</script>

{#snippet crumb()}
  <a class="back" href={back}><Icon name="back" size={15} /> {mode === 'edit' ? 'Back to the adapter' : 'Back to the adapters'}</a>
{/snippet}

<PageHeader
  {title}
  context={mode === 'new' ? 'Add a DVB adapter to the config file.' : 'Changes are written to the config file. A new tuning retunes the adapter; streams keep running.'}
  {crumb}
/>

<div class="pg">
  <ReadOnlyNote />

  {#if failure}
    <div class="panel alert">Could not open the editor: {failure}</div>
  {:else if missing}
    <div class="panel alert">
      <strong>This adapter is not in the config.</strong>
      It may have been removed. <a href="#/adapters">Go to the adapter list</a>.
    </div>
  {:else if !model || !ctx}
    <div class="panel alert muted" aria-busy="true">Loading the editor.</div>
  {:else}
    {#if changedElsewhere && !conflict}
      <div class="banner" role="status">
        <Icon name="warn" size={16} />
        <span><strong>The configuration changed.</strong> Reload to see the latest version.</span>
        {#if dirty}
          <ConfirmButton small label="Reload" confirmText="Discard your edits and reload?" onconfirm={() => void load()} />
        {:else}
          <button type="button" class="btn small" onclick={() => void load()}>Reload</button>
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
          <ConfirmButton label="Overwrite anyway" confirmText="Replace the latest version with yours?" danger busy={saving} onconfirm={() => save(true)} />
          <button type="button" class="btn" onclick={() => (conflict = null)}>Keep editing</button>
        </div>
      </div>
    {/if}

    {#if general}<div class="panel alert" role="alert">{general}</div>{/if}

    {#if shown.length > 0 && attempted}
      <div class="panel problems" role="alert">
        <strong>{shown.length} {shown.length === 1 ? 'problem' : 'problems'} to fix</strong>
        <ul>
          {#each shown.slice(0, 8) as issue, i (i)}
            <li>
              <button type="button" class="link" onclick={() => (tab = tabOf(issue.path))}><code class="mono">{issue.path || 'adapter'}</code></button>
              {issue.message}
            </li>
          {/each}
          {#if shown.length > 8}<li class="t-small">and {shown.length - 8} more.</li>{/if}
        </ul>
      </div>
    {/if}

    {#if shownTabs.length > 1}
    <div class="tabs hscroll" use:scrollfade role="tablist" aria-label="Sections">
      {#each shownTabs as t (t.key)}
        {@const n = counts(t.key)}
        <button type="button" role="tab" id="tab-{t.key}" aria-selected={tab === t.key} aria-controls="panel-{t.key}" class:active={tab === t.key} onclick={() => (tab = t.key)}>
          {t.label}
          {#if n > 0}<span class="n" aria-label="{n} problems">{n}</span>{/if}
        </button>
      {/each}
    </div>
    {/if}

    <datalist id="mux-ids">
      {#each muxIds as m (m)}<option value={m}></option>{/each}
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
                <Field node={aprops.id} bind:value={draft.id} path="id" required locked={mode === 'edit'} />
                <Field node={aprops.name} bind:value={draft.name} path="name" />
                <Field node={aprops.enabled} bind:value={draft.enabled} path="enabled" label="Enabled (the adapter stays tuned)" />
                <Field node={aprops.type} bind:value={draft.type} path="type" label="Kind of adapter" />
              </div>
              {#if isCi}
                <p class="intro">An external CI card: the multiplex is written through the card and read back descrambled. It needs no tuner.</p>
                <div class="fgrid">
                  <Field node={aprops.multiplex} bind:value={draft.multiplex} path="multiplex" required label="Multiplex to descramble" />
                  <Field node={aprops.bitrate_mbps} bind:value={draft.bitrate_mbps} path="bitrate_mbps" />
                  <Field node={aprops.adapter} bind:value={draft.adapter} path="adapter" label="DVB adapter number" />
                </div>
                <Field node={aprops.ci} bind:value={draft.ci} path="ci" label="CI card" required />
              {:else}
              <fieldset class="hw">
                <legend>Hardware</legend>
                <div class="f">
                  <label for="hw-device">Device found on this machine</label>
                  <select id="hw-device" class="field" disabled={!editable || saving} onchange={pickDevice}>
                    <option value="">{devices.length === 0 ? 'No devices found' : 'Pick a device to fill in the numbers'}</option>
                    {#each devices as d (`${d.adapter}/${d.frontend}`)}
                      <option value={`${d.adapter}/${d.frontend}`} selected={`${d.adapter}/${d.frontend}` === deviceKey}>
                        {d.name} ({devicePath(d.adapter, d.frontend)}){d.used_by && d.used_by !== id ? `, used by ${d.used_by}` : ''}{d.accessible ? '' : ', not accessible'}
                      </option>
                    {/each}
                  </select>
                  {#if picked && !picked.accessible}
                    <p class="err">{picked.access_error ?? 'The device cannot be opened.'} Add the service user to the video group (see docs/dvb.md).</p>
                  {:else if picked && !picked.systems.some((s) => draft?.tune?.system === s || (s.startsWith('dvbc') && draft?.tune?.system === 'dvbc'))}
                    <p class="err">This device supports {picked.systems.map(systemLabel).join(', ')}, not {systemLabel(draft?.tune?.system ?? '')}.</p>
                  {:else if picked && picked.used_by && picked.used_by !== id}
                    <p class="err">Adapter {picked.used_by} already uses this device.</p>
                  {:else}
                    <p class="hint">Or type the numbers below; they match <code class="mono">/dev/dvb/adapterN/frontendM</code>.</p>
                  {/if}
                </div>
                <div class="fgrid">
                  <Field node={aprops.adapter} bind:value={draft.adapter} path="adapter" />
                  <Field node={aprops.frontend} bind:value={draft.frontend} path="frontend" />
                  <Field node={aprops.device_path} bind:value={draft.device_path} path="device_path" />
                </div>
              </fieldset>
              {/if}
            {:else if tab === 'tuning'}
              <p class="intro">The delivery system decides which settings apply. Satellite adapters also need the LNB and, behind a switch, the DiSEqC ports.</p>
              <Field node={aprops.tune} bind:value={draft.tune} path="tune" label="Delivery system" required />
              {#if satellite}
                <Field node={aprops.lnb} bind:value={draft.lnb} path="lnb" label="LNB (default: universal)" />
                <Field node={aprops.diseqc} bind:value={draft.diseqc} path="diseqc" label="DiSEqC switches" />
              {/if}
            {:else if tab === 'reception'}
              <p class="intro">How the adapter waits for lock and how it filters the transport stream.</p>
              <div class="fgrid">
                <Field node={aprops.pid_filter} bind:value={draft.pid_filter} path="pid_filter" label="PID filtering" />
                <Field node={aprops.max_filters} bind:value={draft.max_filters} path="max_filters" />
                <Field node={aprops.lock_timeout_s} bind:value={draft.lock_timeout_s} path="lock_timeout_s" />
                <Field node={aprops.relock_grace_s} bind:value={draft.relock_grace_s} path="relock_grace_s" />
                <Field node={aprops.no_data_restart_s} bind:value={draft.no_data_restart_s} path="no_data_restart_s" />
                <Field node={aprops.dvr_buffer_kb} bind:value={draft.dvr_buffer_kb} path="dvr_buffer_kb" />
              </div>
            {:else}
              <p class="intro">Default descrambling for the inputs of this adapter that have none of their own.</p>
              <Field node={aprops.descramble} bind:value={draft.descramble} path="descramble" label="Default descrambling" />
              <p class="intro">A CAM in the CI slot of this card, with its own settings.</p>
              <Field node={aprops.ci} bind:value={draft.ci} path="ci" label="CAM in the CI slot" />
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
          {saving ? 'Saving' : mode === 'new' ? 'Create adapter' : 'Review changes'}
        </button>
      </footer>
    </form>
    <ReviewDialog
      bind:open={reviewing}
      before={stableJson(baseObj, 2)}
      after={stableJson(mine, 2)}
      planPath={`/adapters/${encodeURIComponent(id ?? '')}/plan`}
      planBody={() => mine}
      {saving}
      onconfirm={() => save()}
    />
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
  .hw {
    border: 1px solid var(--line);
    border-radius: 8px;
    padding: 12px 16px 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
    margin: 0;
  }
  .hw legend {
    padding: 0 6px;
    font-size: 14px;
    font-weight: 600;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    max-width: 560px;
  }
  .f label {
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .hint,
  .err {
    margin: 0;
    font-size: 12.5px;
    color: var(--muted);
  }
  .err {
    color: var(--alarm);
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
</style>
