<script lang="ts">
  import { scrollfade } from '../lib/scrollfade';
  // Create or edit one multiplex with a form drawn from the config schema, like the stream editor.
  // Saving sends the revision the form was loaded at (If-Match): when the config moved on meanwhile
  // the server answers 409 and the page offers to re-apply the edits on the latest version, or to
  // overwrite after a confirmation. Problems from the server (422) appear at their fields. The
  // services are drawn here: each one picks a stream from the config, and the form checks service
  // ids and channel numbers for clashes before anything is sent.
  import { onMount } from 'svelte';
  import type { ConfigView, MuxWrite } from '../lib/api-types';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import { muxHref } from '../lib/router.svelte';
  import {
    MUX_TABS,
    multiplexRelative,
    muxTabOf,
    networkLcns,
    networkIssues,
    newDelivery,
    nextLcn,
    nextServiceId,
    serviceIssues,
    type CfgMux,
    type MuxTabKey,
  } from '../lib/muxcfg';
  import { loadSchema, prune, validate, type Issue, type Node, type SchemaModel } from '../lib/schema';
  import { clearStoredSecrets, clone, mergeStream } from '../lib/streamedit';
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
  let muxNode = $state.raw<Node | null>(null);
  let failure = $state<string | null>(null);
  let missing = $state(false);

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let draft = $state<any>({});
  /** The pruned multiplex as it was loaded: what "changed" is measured against and merged from. */
  let baseObj = $state.raw<Obj>({});
  let revision = $state('');
  let seqAtLoad = $state(0);

  let tab = $state<MuxTabKey>('general');
  let attempted = $state(false);
  let saving = $state(false);
  let reviewing = $state(false);
  let serverIssues = $state.raw<Issue[]>([]);
  let general = $state<string | null>(null);
  let conflict = $state<{ revision: string | null } | null>(null);

  const mprops = $derived(model && muxNode ? (model.resolve(muxNode).node.properties ?? {}) : {});
  const svcNode = $derived<Node | undefined>(model && mprops.services ? model.shape(mprops.services).item : undefined);
  const svcProps = $derived(model && svcNode ? (model.shape(svcNode).node.properties ?? {}) : {});
  const editable = $derived(live.canEditConfig);

  const mine = $derived(model && muxNode ? ((prune(model, muxNode, draft) as Obj | undefined) ?? {}) : {});
  const dirty = $derived(JSON.stringify(mine) !== JSON.stringify(baseObj));
  const others = $derived<CfgMux[]>(Object.values(live.muxConfig).filter((m) => m.id !== (mode === 'edit' ? id : null)));
  const clientIssues = $derived<Issue[]>([
    ...(model && muxNode ? validate(model, muxNode, mine) : []),
    ...networkIssues(mine as Partial<CfgMux>),
    ...serviceIssues({ ...(mine as Partial<CfgMux>), id: id ?? undefined }, others),
  ]);
  const shown = $derived<Issue[]>(attempted ? [...clientIssues, ...serverIssues] : serverIssues);
  /** Problems the form shows while it is edited, so a clash is visible before saving. */
  const liveIssues = $derived<Issue[]>(
    attempted ? shown : [...serviceIssues({ ...(mine as Partial<CfgMux>), id: id ?? undefined }, others), ...serverIssues],
  );

  $effect(() => {
    if (ctx) {
      ctx.issues = liveIssues;
      ctx.readonly = !editable || saving;
    }
  });

  const changedElsewhere = $derived(
    live.configChange.seq > seqAtLoad &&
      live.configChange.revision !== revision &&
      ['file', 'api'].includes(live.configChange.source),
  );

  function counts(key: MuxTabKey): number {
    return liveIssues.filter((i) => muxTabOf(i.path) === key).length;
  }

  async function freshRevision(): Promise<string> {
    return (await api.read<ConfigView>('/config')).revision;
  }

  async function load() {
    failure = null;
    missing = false;
    try {
      const m = await loadSchema();
      const node = m.def('Multiplex');
      if (!node) throw new Error('The config schema has no multiplex definition.');
      model = m;
      muxNode = node;
      ctx = new FormContext(m);

      let data: Obj;
      if (mode === 'edit' && id) {
        const reply = await api.read<Obj>(`/multiplexes/${encodeURIComponent(id)}`);
        data = reply.data;
        revision = reply.revision;
      } else if (from) {
        const reply = await api.read<Obj>(`/multiplexes/${encodeURIComponent(from)}`);
        data = clearStoredSecrets(reply.data) as Obj;
        data.id = `${from}-copy`;
        if (typeof data.name === 'string') data.name = `${data.name} (copy)`;
        // A copy must not clash with the original: a transport stream is identified by its
        // TSID and ONID, and a channel number is used once per network.
        delete data.tsid;
        data.services = ((data.services as Obj[] | undefined) ?? []).map((s) => {
          const { lcn: _lcn, ...rest } = s;
          return rest;
        });
        revision = reply.revision;
      } else {
        data = { id: '', bitrate_kbps: 38000, services: [], outputs: [] };
        revision = (await api.read<ConfigView>('/config')).revision;
      }
      draft = clone(data);
      // A new multiplex starts "dirty": nothing is saved yet. An existing one is measured against the load.
      baseObj = mode === 'edit' ? ((prune(m, node, clone(data)) as Obj | undefined) ?? {}) : {};
      seqAtLoad = live.configChange.seq;
      attempted = false;
      serverIssues = [];
      general = null;
      conflict = null;
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'multiplex_not_found') missing = true;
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

  // ---- services ----------------------------------------------------------------------------

  /** The streams of the config, for the picker of a service. */
  const streamOptions = $derived(live.order.map((sid) => ({ id: sid, name: live.rows[sid]?.name ?? sid })));

  function streamLabel(sid: string): string {
    const name = live.rows[sid]?.name;
    return name && name !== sid ? `${name} (${sid})` : sid;
  }

  function addService() {
    const list = [...((draft.services as Obj[] | undefined) ?? [])];
    const used = new Set(list.map((s) => String(s.stream ?? '')));
    const stream = streamOptions.find((s) => !used.has(s.id))?.id ?? '';
    const entry: Obj = { stream, service_id: nextServiceId(list as { service_id: number }[]) };
    if ((draft.nit?.lcn ?? 'eacem') !== 'none') {
      const lcns = [
        ...list.map((s) => s.lcn).filter((n): n is number => typeof n === 'number'),
        ...networkLcns(mine as Partial<CfgMux>, others),
      ];
      entry.lcn = nextLcn(lcns);
    }
    list.push(entry);
    draft.services = list;
  }

  function removeService(i: number) {
    draft.services = (draft.services as Obj[]).filter((_, n) => n !== i);
  }

  function moveService(i: number, by: -1 | 1) {
    const list = draft.services as Obj[];
    const j = i + by;
    if (j < 0 || j >= list.length) return;
    [list[i], list[j]] = [list[j], list[i]];
  }

  function nameOfService(s: Obj): string {
    return (s.name as string | undefined) || (s.stream ? streamLabel(String(s.stream)) : 'New service');
  }

  // ---- delivery ----------------------------------------------------------------------------

  const deliveryTypes: { key: string; label: string }[] = [
    { key: '', label: 'Not sent' },
    { key: 'dvb_c', label: 'DVB-C (cable)' },
    { key: 'dvb_s', label: 'DVB-S (satellite)' },
    { key: 'dvb_s2', label: 'DVB-S2 (satellite)' },
    { key: 'dvb_t', label: 'DVB-T (terrestrial)' },
  ];
  const deliveryType = $derived<string>(draft?.nit?.delivery?.type ?? '');

  function setDelivery(type: string) {
    const next = newDelivery(type);
    draft.nit = { ...(draft.nit ?? {}), delivery: next };
  }

  // ---- saving ------------------------------------------------------------------------------

  function openFirstProblem(issues: Issue[]) {
    if (issues.length > 0) tab = muxTabOf(issues[0].path);
  }

  /** Editing an existing multiplex asks first: the diff and what saving does to the running channels. */
  function review() {
    if (mode === 'new') {
      void save();
      return;
    }
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the multiplex can be saved.');
      return;
    }
    reviewing = true;
  }

  async function save(overwrite = false) {
    if (!model || !muxNode || !editable) return;
    attempted = true;
    general = null;
    if (clientIssues.length > 0) {
      openFirstProblem(clientIssues);
      toasts.show('warn', 'Some settings need attention before the multiplex can be saved.');
      return;
    }
    saving = true;
    serverIssues = [];
    try {
      const rev = overwrite ? await freshRevision() : revision;
      const reply =
        mode === 'new'
          ? await api.change<MuxWrite>('POST', '/multiplexes', rev, mine)
          : await api.change<MuxWrite>('PUT', `/multiplexes/${encodeURIComponent(id ?? '')}`, rev, mine);
      toasts.show('ok', mode === 'new' ? `Multiplex ${reply.data.id} created.` : `Multiplex ${reply.data.id} saved.`);
      baseObj = mine;
      revision = reply.data.revision;
      window.location.hash = muxHref(reply.data.id);
    } catch (e) {
      if (e instanceof ApiFailure) {
        if (e.status === 409 && e.code === 'revision_conflict') {
          conflict = { revision: e.revision };
        } else if (e.code === 'multiplex_exists') {
          serverIssues = [{ path: 'id', message: 'A multiplex with this id already exists. Pick another id.' }];
          tab = 'general';
        } else if (e.code === 'config_invalid' || e.status === 422) {
          serverIssues = e.details.map((d) => ({ path: multiplexRelative(d.path), message: d.message }));
          if (serverIssues.length === 0) general = e.message;
          openFirstProblem(serverIssues);
        } else if (e.code === 'config_read_only') {
          general = 'The configuration is read-only on this server. Nothing was saved.';
        } else if (e.code === 'multiplex_not_found') {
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
    if (!model || !muxNode) return;
    try {
      if (mode === 'new') {
        revision = await freshRevision();
        conflict = null;
        toasts.show('info', 'Reloaded the config. Your multiplex is unchanged; save again.');
        return;
      }
      const reply = await api.read<Obj>(`/multiplexes/${encodeURIComponent(id ?? '')}`);
      const theirs = (prune(model, muxNode, clone(reply.data)) as Obj | undefined) ?? {};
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
      if (e instanceof ApiFailure && e.code === 'multiplex_not_found') {
        conflict = null;
        missing = true;
      } else toasts.show('bad', `Could not reload: ${errorText(e)}`);
    }
  }

  function discardAndReload() {
    void load();
  }

  const title = $derived(mode === 'new' ? (from ? `Duplicate ${from}` : 'New multiplex') : `Edit ${draft?.name || id}`);
  const back = $derived(mode === 'edit' && id ? muxHref(id) : '#/multiplexes');
</script>

{#snippet crumb()}
  <a class="back" href={back}><Icon name="back" size={15} /> {mode === 'edit' ? 'Back to the multiplex' : 'Back to the multiplexes'}</a>
{/snippet}

<PageHeader
  {title}
  context={mode === 'new' ? 'Combine streams into one transport stream and add it to the config file.' : 'Changes are written to the config file and applied to this multiplex only.'}
  {crumb}
/>

<div class="pg">
  <ReadOnlyNote />

  {#if failure}
    <div class="panel alert">Could not open the editor: {failure}</div>
  {:else if missing}
    <div class="panel alert">
      <strong>This multiplex is not in the config.</strong>
      It may have been removed. <a href="#/multiplexes">Go to the multiplex list</a>.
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
              <button type="button" class="link" onclick={() => (tab = muxTabOf(issue.path))}>
                <code class="mono">{issue.path || 'multiplex'}</code>
              </button>
              {issue.message}
            </li>
          {/each}
          {#if shown.length > 8}<li class="t-small">and {shown.length - 8} more.</li>{/if}
        </ul>
      </div>
    {/if}

    <div class="tabs hscroll" use:scrollfade role="tablist" aria-label="Sections">
      {#each MUX_TABS as t (t.key)}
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
              <Field node={mprops.id} bind:value={draft.id} path="id" required locked={mode === 'edit'} />
              <Field node={mprops.name} bind:value={draft.name} path="name" />
              <Field node={mprops.description} bind:value={draft.description} path="description" />
              <Field node={mprops.tags} bind:value={draft.tags} path="tags" />
              <Field node={mprops.enabled} bind:value={draft.enabled} path="enabled" label="Enabled (the multiplex runs)" />
            </div>
            <h3>Transport stream</h3>
            <div class="fgrid">
              <Field node={mprops.tsid} bind:value={draft.tsid} path="tsid" label="TSID (transport_stream_id)" required />
              <Field node={mprops.onid} bind:value={draft.onid} path="onid" label="ONID (original_network_id)" required />
              <Field node={mprops.provider} bind:value={draft.provider} path="provider" label="Service provider name" />
            </div>
            <h3>Bit rate and timing</h3>
            <div class="fgrid">
              <Field node={mprops.bitrate_kbps} bind:value={draft.bitrate_kbps} path="bitrate_kbps" label="Constant bit rate (kbit/s)" required />
              <Field node={mprops.delay_ms} bind:value={draft.delay_ms} path="delay_ms" label="Smoothing delay (ms)" />
            </div>
            <p class="intro">
              The multiplex always sends exactly this bit rate and fills the rest with null packets. The services must fit inside it; nothing is transcoded.
            </p>
            <h3>Output PIDs</h3>
            <Field node={mprops.pids} bind:value={draft.pids} path="pids" bare />
          {:else if tab === 'services'}
            <p class="intro">
              Each service is a program of a stream. The service ID identifies it in this multiplex; the channel number is what a receiver shows, and must be unique in the whole network.
            </p>
            {#if ctx.at('services').length > 0}<p class="err">{ctx.at('services').join(' ')}</p>{/if}
            {#each (draft.services ?? []) as service, i (i)}
              {@const at = `services[${i}]`}
              {@const bad = ctx.under(at)}
              <section class="card" class:bad={bad > 0} aria-label="Service {i + 1}">
                <header>
                  <span class="idx num" aria-hidden="true">{i + 1}</span>
                  <strong class="svcname">{nameOfService(service)}</strong>
                  {#if bad > 0}<span class="badge" role="status">{bad} {bad === 1 ? 'problem' : 'problems'}</span>{/if}
                  <span class="sp"></span>
                  <button type="button" class="ib" disabled={!editable || i === 0} aria-label="Move service {i + 1} up" onclick={() => moveService(i, -1)}>
                    <Icon name="up" size={16} />
                  </button>
                  <button type="button" class="ib" disabled={!editable || i === draft.services.length - 1} aria-label="Move service {i + 1} down" onclick={() => moveService(i, 1)}>
                    <Icon name="down" size={16} />
                  </button>
                  <button type="button" class="ib danger" disabled={!editable} aria-label="Remove service {i + 1}" onclick={() => removeService(i)}>
                    <Icon name="close" size={16} />
                  </button>
                </header>
                <div class="svcgrid">
                  <div class="f">
                    <label for="svc-{i}-stream">Stream<span class="req" aria-label="(required)">*</span></label>
                    <select
                      id="svc-{i}-stream"
                      class="field"
                      disabled={!editable || saving}
                      aria-invalid={ctx.at(`${at}.stream`).length > 0}
                      onchange={(e) => (draft.services[i].stream = e.currentTarget.value)}
                    >
                      <option value="" selected={!service.stream} disabled>Pick a stream</option>
                      {#each streamOptions as s (s.id)}
                        <option value={s.id} selected={service.stream === s.id}>{streamLabel(s.id)}</option>
                      {/each}
                      {#if service.stream && !streamOptions.some((s) => s.id === service.stream)}
                        <option value={service.stream} selected>{service.stream} (not in the config)</option>
                      {/if}
                    </select>
                    {#if ctx.at(`${at}.stream`).length > 0}<p class="err">{ctx.at(`${at}.stream`).join(' ')}</p>{/if}
                  </div>
                  <Field node={svcProps.service_id} bind:value={draft.services[i].service_id} path="{at}.service_id" label="Service ID" required />
                  <Field node={svcProps.lcn} bind:value={draft.services[i].lcn} path="{at}.lcn" label="Channel number (LCN)" />
                  <Field node={svcProps.name} bind:value={draft.services[i].name} path="{at}.name" label="Service name" />
                </div>
                <details class="more" open={['pnr', 'provider', 'type', 'pid_base', 'eit', 'visible'].some((k) => (ctx?.under(`${at}.${k}`) ?? 0) > 0)}>
                  <summary>More options</summary>
                  <div class="svcgrid">
                    <Field node={svcProps.pnr} bind:value={draft.services[i].pnr} path="{at}.pnr" label="Program number in the stream" />
                    <Field node={svcProps.provider} bind:value={draft.services[i].provider} path="{at}.provider" label="Provider name" />
                    <Field node={svcProps.type} bind:value={draft.services[i].type} path="{at}.type" label="Service type" />
                    <Field node={svcProps.pid_base} bind:value={draft.services[i].pid_base} path="{at}.pid_base" label="First PID of the block" />
                    <Field node={svcProps.eit} bind:value={draft.services[i].eit} path="{at}.eit" label="EIT" />
                    <Field node={svcProps.visible} bind:value={draft.services[i].visible} path="{at}.visible" label="Visible in the channel list" />
                  </div>
                </details>
                <div class="scr">
                  <p class="t-small">ECM and EMM PIDs of a multiplex come from 0x1F00 to 0x1FFE.</p>
                  <Field node={svcProps.scramble} bind:value={draft.services[i].scramble} path="{at}.scramble" label="Simulcrypt scrambling" />
                </div>
              </section>
            {/each}
            <div class="addrow">
              <button type="button" class="btn" disabled={!editable || saving} onclick={addService}>
                <Icon name="plus" size={15} /> Add service
              </button>
              {#if streamOptions.length === 0}
                <span class="t-small">There are no streams yet. Add a stream first.</span>
              {/if}
            </div>
          {:else if tab === 'nit'}
            <h3>Network</h3>
            <div class="fgrid">
              <Field node={mprops.network_id} bind:value={draft.network_id} path="network_id" label="Network ID" />
              <Field node={mprops.network_name} bind:value={draft.network_name} path="network_name" label="Network name" />
              <Field node={mprops.charset} bind:value={draft.charset} path="charset" label="Text encoding of names" />
            </div>
            <p class="intro">
              Multiplexes with the same network ID form one network: each lists the others in its NIT, so a receiver finds all of them in one search. Network ID and name are needed while the NIT is generated.
            </p>
            <h3>Network information table</h3>
            <Field node={mprops.nit} bind:value={draft.nit} path="nit" bare skip={['delivery']} />
            <h3>Delivery system</h3>
            <div class="fgrid">
              <div class="f">
                <label for="delivery-type">Delivery system descriptor</label>
                <select
                  id="delivery-type"
                  class="field"
                  disabled={!editable || saving}
                  onchange={(e) => setDelivery(e.currentTarget.value)}
                >
                  {#each deliveryTypes as t (t.key)}
                    <option value={t.key} selected={deliveryType === t.key}>{t.label}</option>
                  {/each}
                </select>
                <p class="hint">Tells receivers where this multiplex is broadcast. Leave it off when only the services matter.</p>
              </div>
            </div>
            {#if draft.nit?.delivery}
              <Field node={mprops.nit && model ? (model.resolve(mprops.nit).node.properties?.delivery ?? {}) : {}} bind:value={draft.nit.delivery} path="nit.delivery" bare />
            {/if}
            <h3>Event information table</h3>
            <Field node={mprops.eit} bind:value={draft.eit} path="eit" bare />
            <h3>Time</h3>
            <Field node={mprops.time} bind:value={draft.time} path="time" bare />
            <h3>Table repetition</h3>
            <Field node={mprops.si} bind:value={draft.si} path="si" bare />
          {:else if tab === 'outputs'}
            <p class="intro">The multiplexer sets the pace, so outputs send what it produces. UDP, HTTP-TS and SRT are available.</p>
            <Field node={mprops.outputs} bind:value={draft.outputs} path="outputs" label="Outputs" offer={['udp', 'http_ts', 'srt']} />
          {:else if tab === 'access'}
            <p class="intro">Who may watch this multiplex. Without an override the global access policy applies.</p>
            <Field node={mprops.play} bind:value={draft.play} path="play" label="Override the access policy for this multiplex" />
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
          {saving ? 'Saving' : mode === 'new' ? 'Create multiplex' : 'Review changes'}
        </button>
      </footer>
    </form>
    <ReviewDialog
      bind:open={reviewing}
      before={stableJson(baseObj, 2)}
      after={stableJson(mine, 2)}
      planPath={`/multiplexes/${encodeURIComponent(id ?? '')}/plan`}
      planBody={() => mine}
      {saving}
      onconfirm={() => save()}
    />
  {/if}
</div>

<style>
  .scr {
    margin-top: 10px;
  }
  .scr p {
    margin: 0 0 6px;
  }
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
  .sec h3 {
    margin: 6px 0 -4px;
    font-size: 15px;
    font-weight: 600;
  }
  .sec h3:first-child {
    margin-top: 0;
  }
  .intro {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-size: 13px;
  }
  .hint {
    margin: 0;
    color: var(--muted);
    font-size: 12.5px;
  }
  .fgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 14px 18px;
    align-items: start;
  }
  .f {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 0;
  }
  .f label {
    font-size: 13px;
    font-weight: 500;
  }
  .req {
    margin-left: 3px;
    color: var(--alarm);
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 12px 14px 14px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--surface-2);
  }
  .card.bad {
    border-color: color-mix(in srgb, var(--alarm) 55%, var(--line));
  }
  .card header {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .idx {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--accent) 14%, var(--surface));
    color: var(--accent);
    font-size: 12px;
    font-weight: 600;
  }
  .svcname {
    font-size: 15px;
  }
  .badge {
    padding: 0 7px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--alarm) 14%, var(--surface));
    color: var(--alarm);
    font-size: 12px;
    font-weight: 600;
    line-height: 18px;
  }
  .svcgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
    gap: 12px 16px;
    align-items: start;
  }
  .more summary {
    cursor: pointer;
    color: var(--muted);
    font-size: 13.5px;
    margin-bottom: 10px;
  }
  .ib {
    all: unset;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 30px;
    border-radius: 6px;
    cursor: pointer;
    color: var(--muted);
  }
  .ib:hover:not(:disabled) {
    background: var(--surface);
    color: var(--ink);
  }
  .ib.danger:hover:not(:disabled) {
    color: var(--alarm);
  }
  .ib:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .ib:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .addrow {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 10px;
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
