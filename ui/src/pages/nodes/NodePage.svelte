<script lang="ts">
  // The page of one node, whatever it is to this server (an upstream, a downstream, a neighbor in the
  // cluster, a server whose dashboard is opened from here; a mutual link has two entries on one page).
  // The sections edit a draft of the entry as it is written in the config, at its own place; Save goes
  // through the usual review (or saves at once with an Undo message when review is off). What is live
  // (state, pulls, load) refreshes by itself and never overwrites what you are typing.
  import { onMount, untrack } from 'svelte';
  import { api, ApiFailure, errorText } from '../../lib/api';
  import type { NodeDetail, NodeEntryDetail, NodeRow, ServerOverview, TestResponse } from '../../lib/api-types';
  import { auth } from '../../lib/auth.svelte';
  import ConfigEditDialogs from '../../lib/components/ConfigEditDialogs.svelte';
  import ConfirmButton from '../../lib/components/ConfirmButton.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import PageHeader from '../../lib/components/PageHeader.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { ConfigEdit } from '../../lib/configedit.svelte';
  import { copyText } from '../../lib/clipboard';
  import { maintenanceConfirm } from '../../lib/cluster';
  import { live } from '../../lib/live.svelte';
  import type { Handover } from '../../lib/link';
  import { canTurnOff, editEntry, isTurnedOff, RELATION_HINT, RELATION_WORD, rowModel, sectionOf, type NodeGroup, type Relation } from '../../lib/nodes';
  import { clusterFallback, recordingNotes, recordingProblem, type RecordingChannel } from '../../lib/nodedvr';
  import { testLine } from '../../lib/nodewizard';
  import { leaving, sharingProblem, type Controller, type SharedPart } from '../../lib/sharing';
  import { controllerOf, loadSharedView } from '../../lib/sharingview';
  import {
    accessProblem,
    accessOf,
    changedKeys,
    changeWords,
    downstreamProblems,
    neighborProblems,
    readEntry,
    replaceEntry,
    upstreamProblems,
  } from '../../lib/nodepage';
  import { servers } from '../../lib/servers.svelte';
  import { target } from '../../lib/target.svelte';
  import { toasts } from '../../lib/toast.svelte';
  import HandoverDialog from './HandoverDialog.svelte';
  import DownstreamSections from './DownstreamSections.svelte';
  import MirrorRules from './MirrorRules.svelte';
  import NeighborSections from './NeighborSections.svelte';
  import NodeAccess from './NodeAccess.svelte';
  import UpstreamSections from './UpstreamSections.svelte';
  import FormSection from '../../lib/form/FormSection.svelte';
  import '../../lib/drawer.css';
  import './nodepage.css';

  type Obj = Record<string, unknown>;
  const POLL_MS = 3000;
  const SUMMARY_MS = 10_000;
  const clone = <T,>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
  const ORDER = ['upstream', 'downstream', 'neighbor', 'managed'];

  let { id }: { id: string } = $props();

  const edit = new ConfigEdit();
  const canEdit = $derived(auth.canAdmin);

  let detail = $state.raw<NodeDetail | null>(null);
  let missing = $state(false);
  let failure = $state<string | null>(null);
  /** What is saved, and the draft the sections edit, by relation. */
  let stored = $state.raw<Record<string, Obj>>({});
  let drafts = $state<Record<string, Obj>>({});
  let generated = $state<Record<string, boolean>>({});
  let attempted = $state(false);
  let serverNow = $state(Date.now());
  /** The shared parts this node is given and who the controller is (`GET /cluster/shared`), for the Sharing section. */
  let shared = $state.raw<{ parts: SharedPart[] | null; controller: Controller | null }>({ parts: null, controller: null });

  onMount(() => {
    live.watchNodes();
    live.watchLink();
    const timer = window.setInterval(() => void load(false), POLL_MS);
    const warn = (e: BeforeUnloadEvent) => {
      if (dirtyCount > 0) e.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => {
      live.unwatchNodes();
      live.unwatchLink();
      window.clearInterval(timer);
      window.removeEventListener('beforeunload', warn);
    };
  });

  /** Who the controller is and which parts of the shared configuration this node is given; the section stays as it was when the cluster does not answer. */
  async function loadShared(d: NodeDetail) {
    if (!d.entries.some((e) => e.row.relation === 'neighbor')) {
      shared = { parts: null, controller: null };
      return;
    }
    try {
      const v = await loadSharedView();
      shared = { parts: v.nodes.find((n) => n.id === d.id)?.parts ?? null, controller: await controllerOf(v, shared.controller) };
    } catch {
      // The section is read-only until the cluster answers.
      shared = { parts: null, controller: shared.controller ?? { self: false, id: null, href: null } };
    }
  }

  /** Reads the node. `reset` makes every draft the saved entry again (after a save). */
  async function load(reset: boolean) {
    try {
      const d = await api.get<NodeDetail>(`/nodes/${encodeURIComponent(id)}`);
      void loadShared(d);
      missing = false;
      failure = null;
      serverNow = Date.now();
      const nextStored: Record<string, Obj> = {};
      for (const e of d.entries) {
        const rel = e.row.relation;
        const entry = (e.entry ?? {}) as Obj;
        nextStored[rel] = entry;
        const before = stored[rel];
        const draft = drafts[rel];
        // A draft nobody touched follows the saved entry; one that was edited stays as it is.
        if (reset || !draft || (before && JSON.stringify(before) === JSON.stringify(draft))) drafts[rel] = clone(entry);
      }
      for (const rel of Object.keys(drafts)) if (!(rel in nextStored)) delete drafts[rel];
      if (reset) generated = {};
      stored = nextStored;
      detail = d;
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 404) {
        missing = true;
        detail = null;
      } else {
        failure = errorText(e);
      }
    }
  }
  $effect(() => {
    void id;
    untrack(() => {
      detail = null;
      drafts = {};
      stored = {};
      missing = false;
      void load(true);
    });
  });

  // ---- what the page knows ------------------------------------------------------------------------

  const parts = $derived<NodeEntryDetail[]>(detail ? [...detail.entries].sort((a, b) => ORDER.indexOf(a.row.relation) - ORDER.indexOf(b.row.relation)) : []);
  const group = $derived<NodeGroup | null>(detail ? { key: id, id, rows: parts.map((p) => p.row) } : null);
  let summaries = $state.raw<ServerOverview[]>([]);
  const model = $derived(group ? rowModel(group, new Map(summaries.filter((s) => !s.local && s.name).map((s) => [s.name as string, s]))) : null);
  const title = $derived(model?.title ?? id);
  const multiple = $derived(parts.length > 1);
  /** The entry the dashboard access sits on: the one that has it, else the first. */
  const accessPart = $derived(parts.find((p) => p.row.manage?.url || (p.row.relation === 'managed')) ?? parts[0] ?? null);
  const neighborLive = $derived.by(() => {
    const live = parts.find((p) => p.row.relation === 'neighbor')?.row.live;
    return live?.kind === 'neighbor' ? live : null;
  });
  /** The dashboard address written on a cluster node (`api_url`): opened in a tab of its own, as the old Cluster page did. */
  const neighborUrl = $derived.by(() => {
    const url = stored.neighbor?.api_url;
    return typeof url === 'string' && url !== '' ? url.replace(/\/+$/, '') : null;
  });
  const thisServer = $derived(parts.some((p) => p.row.this_server));
  const upstreamIds = $derived((live.nodes?.nodes ?? []).filter((n) => n.relation === 'upstream').map((n) => n.id));
  const others = $derived(upstreamIds.filter((u) => u !== id));
  const inputs = $derived(live.link?.inputs ?? []);

  const changed = (rel: string): string[] => (stored[rel] && drafts[rel] ? changedKeys(stored[rel], drafts[rel]) : []);
  const dirtyCount = $derived(parts.reduce((n, p) => n + changed(p.row.relation).length, 0));

  /** What stops a save, by relation, as one sentence (the sections show the detail at the field). */
  function problemOf(rel: string): string | null {
    const d = drafts[rel];
    if (!d) return null;
    const list = rel === 'upstream' ? upstreamProblems(d) : rel === 'downstream' ? downstreamProblems(d) : rel === 'neighbor' ? neighborProblems(d) : {};
    const first = Object.values(list)[0];
    if (first) return first;
    if (rel === 'neighbor') {
      const sharing = sharingProblem(d);
      if (sharing) return sharing;
      const recording = recordingProblem(d);
      if (recording) return recording;
    }
    const access = accessOf(d, rel);
    return accessProblem(access, rel);
  }
  const blocking = $derived(parts.map((p) => problemOf(p.row.relation)).find((p) => p !== null) ?? null);

  // The other servers' own numbers, for the dashboard access section.
  $effect(() => {
    if (!accessPart) return;
    let alive = true;
    const run = async () => {
      try {
        const rows = await api.get<ServerOverview[]>('/servers/overview');
        if (alive) summaries = rows;
      } catch {
        // The facts stay as they were.
      }
    };
    void run();
    const timer = window.setInterval(() => void run(), SUMMARY_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  });
  const summaryOf = (part: NodeEntryDetail): ServerOverview | null => {
    const name = accessOf(drafts[part.row.relation] ?? {}, part.row.relation).name;
    return summaries.find((s) => !s.local && s.name !== null && s.name !== undefined && (s.name === part.row.id || s.name === part.row.name || (name !== '' && s.name === name))) ?? null;
  };

  // ---- save -------------------------------------------------------------------------------------------

  let handover = $state<Handover | null>(null);
  let handoverOpen = $state(false);

  async function save() {
    attempted = true;
    if (blocking) {
      toasts.show('warn', blocking, 7000);
      return;
    }
    const changing = parts.filter((p) => changed(p.row.relation).length > 0);
    if (changing.length === 0) return;
    const snapshot = Object.fromEntries(changing.map((p) => [p.row.relation, clone(drafts[p.row.relation])]));
    const keys = Object.fromEntries(changing.filter((p) => generated[p.row.relation]).map((p) => [p.row.relation, String(drafts[p.row.relation].key ?? '')]));
    const rows = changing.map((p) => p.row);
    // What a change of the sharing takes away from the node is said before the diff.
    const neighbor = changing.find((p) => p.row.relation === 'neighbor');
    const channels = (live.configRaw as { streams?: { id: string; category?: string | null; tags?: string[] | null }[] } | null)?.streams ?? null;
    const recorded = (live.configRaw as { streams?: RecordingChannel[] } | null)?.streams ?? null;
    const note = neighbor
      ? [
          ...leaving(neighbor.row.id, neighbor.components ?? [], stored.neighbor ?? {}, snapshot.neighbor ?? {}, channels),
          ...recordingNotes(neighbor.row.id, stored.neighbor ?? {}, snapshot.neighbor ?? {}, recorded, clusterFallback(live.configRaw)),
        ].join(' ')
      : '';
    await edit.start({
      title: `Save ${title}`,
      note: note !== '' ? note : undefined,
      build: (config) => {
        let next: Obj | null = config;
        for (const row of rows) {
          next = replaceEntry(next, row, snapshot[row.relation]);
          if (!next) return null;
        }
        return next;
      },
      view: (config) => Object.fromEntries(rows.map((r) => [r.spelling, sectionOf(config, r.spelling)])),
      saved: `${title} saved.`,
      gone: `${title} is no longer in the configuration, or is written somewhere else now. Reload the page.`,
      then: async () => {
        await load(true);
        const rel = Object.keys(keys)[0];
        if (rel && keys[rel]) offerHandover(rel, snapshot[rel], keys[rel]);
      },
    });
  }

  /** After a key was made here: what the other server needs, shown once. */
  function offerHandover(rel: string, entry: Obj, key: string) {
    const linkId = live.link?.id ?? live.nodes?.self.link_id ?? '';
    if (rel === 'downstream') {
      handover = { kind: 'peer', id: String(entry.id ?? id), key, linkId, url: live.link?.advertise ?? live.link?.default_advertise ?? '' };
    } else {
      handover = { kind: 'upstream', id: String(entry.peer ?? ''), key, linkId, url: String(entry.url ?? '') };
    }
    handoverOpen = true;
  }

  function discard() {
    for (const p of parts) drafts[p.row.relation] = clone(stored[p.row.relation] ?? {});
    generated = {};
    attempted = false;
  }

  // ---- the actions of the header ---------------------------------------------------------------------

  let busy = $state(false);
  let test = $state<{ running: boolean; line: string | null; ok: boolean; details: { label: string; value: string }[] }>({ running: false, line: null, ok: true, details: [] });

  async function runTest() {
    const part = parts.find((p) => p.row.relation !== 'neighbor');
    if (!part) return;
    const rel = part.row.relation;
    test = { running: true, line: null, ok: true, details: [] };
    try {
      const node = { ...clone(drafts[rel] ?? {}), id: part.row.id };
      const r = await api.post<TestResponse>('/nodes/test', { relation: rel, id: part.row.id, node });
      test = { running: false, line: testLine(r.summary, r.latency_ms), ok: r.ok, details: r.details ?? [] };
    } catch (e) {
      test = { running: false, line: errorText(e), ok: false, details: [] };
    }
  }

  async function openDashboard() {
    await servers.select(id);
    if (servers.needsToken) {
      toasts.show('warn', `Choose ${title} in the server switcher to enter its API token.`);
      return;
    }
    if (servers.error) {
      toasts.show('bad', servers.error);
      return;
    }
    window.location.hash = '#/overview';
  }

  async function maintenance(on: boolean) {
    busy = true;
    try {
      await api.post(`/cluster/nodes/${encodeURIComponent(id)}/${on ? 'drain' : 'undrain'}`);
      toasts.show('ok', on ? `Node ${id} is in maintenance: its jobs and the streams that take their input from it move away, a few at a time.` : `Maintenance of ${id} ended: it takes jobs again and streams return to it gradually.`);
      await load(false);
    } catch (e) {
      toasts.show('bad', `Node ${id}: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }

  async function rotate(row: NodeRow) {
    try {
      await api.post(`/nodes/${encodeURIComponent(row.id)}/rotate?relation=${row.relation}`);
      toasts.show('ok', `The key of ${row.relation} ${row.id} is being rotated. Both servers switch by themselves.`, 8000);
      await load(false);
    } catch (e) {
      toasts.show('bad', `Rotating the key of ${row.id}: ${errorText(e)}`, 9000);
    }
  }

  function turnOff(row: NodeRow, on: boolean) {
    void edit.start({
      title: `${on ? 'Turn on' : 'Turn off'} ${row.relation} ${row.id}`,
      build: (config) => editEntry(config, row, { enabled: on }),
      view: (config) => sectionOf(config, row.spelling),
      saved: `${row.id} turned ${on ? 'on' : 'off'}.`,
      then: () => load(true),
    });
  }

  /** Whether the link reports a key rotation under way for this entry (a second one waits for it). */
  function rotatingNow(row: NodeRow): boolean {
    const views = row.relation === 'upstream' ? live.link?.upstreams : live.link?.peers;
    return views?.find((v) => v.id === row.id)?.rotating === true;
  }

  /** What a removal ends or leaves behind, in a sentence for the review (empty: nothing to warn about). */
  function removalNote(row: NodeRow): string | undefined {
    if (row.relation === 'downstream') {
      const pulls = (live.link?.sessions ?? []).filter((s) => s.peer === row.id).length;
      return pulls > 0 ? `${pulls} running ${pulls === 1 ? 'pull ends' : 'pulls end'} when this is saved.` : undefined;
    }
    if (row.relation === 'upstream') {
      const streams = new Set(inputs.filter((i) => i.providers.some((p) => p.id === row.id)).map((i) => i.stream));
      const rules = mirrorUses(row.id);
      const parts: string[] = [];
      if (streams.size > 0) parts.push(`${streams.size} ${streams.size === 1 ? 'stream' : 'streams'}`);
      if (rules > 0) parts.push(`${rules} mirror ${rules === 1 ? 'rule' : 'rules'}`);
      return parts.length > 0 ? `${parts.join(' and ')} still use this upstream. The server refuses the change until they are changed or removed.` : undefined;
    }
    return undefined;
  }
  /** The mirror rules that take from an upstream, from the config the dashboard holds. */
  function mirrorUses(upstream: string): number {
    const mirrors = ((live.configRaw as { link?: { mirrors?: { from?: string[] }[] } } | null)?.link?.mirrors ?? []);
    return mirrors.filter((m) => (m.from ?? []).includes(upstream)).length;
  }

  function remove(row: NodeRow) {
    void edit.start({
      title: `Remove ${row.relation} ${row.id}`,
      verb: 'Remove',
      note: removalNote(row),
      build: (config) => editEntry(config, row, { remove: true }),
      view: (config) => sectionOf(config, row.spelling),
      saved: `${row.id} removed.`,
      then: async () => {
        await load(true);
        if (missing) window.location.hash = '#/nodes';
      },
    });
  }

  // Rename: an upstream, a downstream or a neighbor keeps its entry; every place that names it follows.
  const RENAME_KIND: Record<string, string> = { upstream: 'link_upstream', downstream: 'link_peer', neighbor: 'cluster_node' };
  let renaming = $state(false);
  let renameOf = $state('');
  let renameTo = $state('');
  const renameParts = $derived(parts.filter((p) => RENAME_KIND[p.row.relation]));
  const renameProblem = $derived(renameTo === '' ? 'Enter the new id.' : !/^[A-Za-z0-9_.-]{1,64}$/.test(renameTo) ? 'Use letters, digits, - _ and . only.' : renameTo === id ? 'This is the id it has already.' : null);

  function startRename() {
    renameOf = renameParts[0]?.row.relation ?? '';
    renameTo = id;
    renaming = true;
  }
  function rename() {
    if (renameProblem || !renameOf) return;
    const old = id;
    const next = renameTo;
    const kind = RENAME_KIND[renameOf];
    renaming = false;
    void edit.start({
      title: `Rename ${renameOf} ${old} to ${next}`,
      build: async (config) => {
        const r = await api.post<{ config: Obj; references: string[] }>('/config/rename-id', { renames: [{ kind, old, new: next }], config });
        return r.config;
      },
      note: 'Every place that names it follows: streams, rules and the other nodes.',
      saved: `Renamed to ${next}.`,
      then: async () => {
        window.location.hash = `#/nodes/${encodeURIComponent(next)}`;
      },
    });
  }

  const wide = $derived(model?.address ?? null);
</script>

<PageHeader title={title} crumbs={[{ label: 'Nodes', href: '#/nodes' }, { label: title }]} plain>
  {#snippet lead()}
    {#if model}
      <div class="head" data-node-page={id}>
        <div class="line">
          {#each model.relations as r (r)}<span class="tag kind rel" title={RELATION_HINT[r as Relation]}>{RELATION_WORD[r as Relation]}</span>{/each}
          {#if model.idLine}<span class="mono idl">{model.idLine}</span>{:else if model.title !== id}<span class="mono idl">{id}</span>{/if}
          {#if thisServer}<span class="tag">This server</span>{/if}
          {#if target.name === id}<span class="tag">Shown now</span>{/if}
          {#each model.states as s, i (i)}
            <span class="st" class:bad={s.bad}>
              <StatusMark status={s.mark} label={s.word} />
              {#if model.states.length > 1}<span class="of">{RELATION_WORD[model.relations[i]].toLowerCase()}</span>{/if}
            </span>
          {/each}
        </div>
        {#each model.states as s, i (i)}{#if s.reason}<p class="why">{s.reason}</p>{/if}{/each}
        {#if wide}
          <div class="addr">
            <span class="mono">{wide}</span>
            <button type="button" class="ib" aria-label="Copy the address of {title}" title="Copy" onclick={() => void copyText(wide, 'Address copied.')}><Icon name="copy" size={14} /></button>
          </div>
        {/if}
        {#if model.facts.length > 0}<p class="facts num">{model.facts.join('  ·  ')}</p>{/if}
        {#if model.maintenance}<p class="why">{model.maintenance}</p>{/if}

        <div class="acts">
          {#if model.dashboard && target.name !== id && !thisServer}
            <button type="button" class="btn small" onclick={() => void openDashboard()}>Open dashboard</button>
          {/if}
          {#if !model.dashboard && !thisServer && neighborUrl}
            <a class="btn small" href="{neighborUrl}/#/nodes" target="_blank" rel="noopener">Open its dashboard</a>
          {/if}
          {#if parts.some((p) => p.row.relation !== 'neighbor') && canEdit}
            <button type="button" class="btn small" disabled={test.running} onclick={() => void runTest()}>{test.running ? 'Testing' : 'Test connection'}</button>
          {/if}
          {#if auth.canOperate && model.canMaintain}
            {#if model.inMaintenance}
              <button type="button" class="btn small" disabled={busy} onclick={() => void maintenance(false)}>End maintenance</button>
            {:else}
              <ConfirmButton
                small
                label="Maintenance"
                confirmText="Put {id} in maintenance?"
                detail={maintenanceConfirm(neighborLive?.maintenance)}
                actionLabel="Start maintenance"
                {busy}
                onconfirm={() => void maintenance(true)}
              />
            {/if}
          {/if}
          {#if canEdit && !thisServer}
            {@const lock = dirtyCount > 0 ? 'Save or discard your changes first.' : undefined}
            {#each parts.filter((p) => p.row.relation === 'upstream' || p.row.relation === 'downstream') as p (p.row.relation)}
              <ConfirmButton small label={multiple ? `Rotate key (${p.row.relation})` : 'Rotate key'} confirmText="Rotate the key of {p.row.id}?" detail="Both servers switch to a new key by themselves." actionLabel="Rotate" disabled={dirtyCount > 0 || rotatingNow(p.row)} title={lock ?? (rotatingNow(p.row) ? 'The key is being rotated already' : 'Both servers switch to a new key by themselves')} onconfirm={() => void rotate(p.row)} />
            {/each}
            {#each parts.filter((p) => canTurnOff(p.row)) as p (p.row.relation)}
              <button type="button" class="btn small" disabled={dirtyCount > 0} title={lock} onclick={() => turnOff(p.row, isTurnedOff(p.row))}>{isTurnedOff(p.row) ? 'Turn on' : 'Turn off'}{multiple ? ` (${p.row.relation})` : ''}</button>
            {/each}
            {#if renameParts.length > 0}
              <button type="button" class="btn small" disabled={dirtyCount > 0} title={lock} onclick={startRename}>Rename</button>
            {/if}
            {#each parts as p (p.row.relation)}
              <ConfirmButton small danger label={multiple ? `Remove (${p.row.relation})` : 'Remove'} confirmText="Remove {p.row.name ?? p.row.id}?" detail="You see the change before it is saved." actionLabel="Review the removal" disabled={dirtyCount > 0} title={lock} onconfirm={() => remove(p.row)} />
            {/each}
          {/if}
        </div>
        {#if test.line}
          <div class="testout" class:bad={!test.ok} role="status" data-test-result>
            <strong>{test.ok ? 'Works' : 'Does not work'}:</strong> {test.line}
            {#if test.details.length > 0}
              <dl class="np-facts">{#each test.details as d (d.label)}<dt>{d.label}</dt><dd>{d.value}</dd>{/each}</dl>
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  {/snippet}
</PageHeader>

<div class="pg np" data-testid="node-page">
  {#if missing}
    <p class="gone" role="alert">There is no node with the id {id}. <a href="#/nodes">Back to the nodes</a></p>
  {:else if !detail}
    {#if failure}<p class="gone bad" role="alert">{failure}</p>{:else}<p class="gone" aria-busy="true">Loading the node.</p>{/if}
  {:else}
    {#if !canEdit}<p class="np-note">Your role can look at this node, not change it.</p>{/if}

    {#each parts as part (part.row.relation)}
      {@const rel = part.row.relation}
      {#if drafts[rel] && stored[rel]}
        <section class="rel-block" data-relation={rel} aria-label={multiple ? `As ${rel === 'upstream' ? 'an upstream' : rel === 'downstream' ? 'a downstream' : `a ${rel}`}` : undefined}>
          {#if multiple}<h2 class="rel-h">As {rel === 'upstream' ? 'an upstream' : rel === 'downstream' ? 'a downstream' : `a ${rel}`}</h2>{/if}
          {#if rel === 'upstream'}
            <UpstreamSections
              bind:entry={drafts[rel]}
              stored={stored[rel]}
              {part}
              {canEdit}
              {others}
              {inputs}
              bind:generated={() => generated[rel] ?? false, (v) => (generated[rel] = v)}
              {attempted}
              named={part.row.spelling === 'nodes'}
            />
            <FormSection title="More rules" intro="Hand-written rules that take over whole servers, with settings the choices above do not have: which outputs the channels get, several upstreams in one rule.">
              <MirrorRules {edit} upstream={part.row.id} upstreams={upstreamIds} {canEdit} />
            </FormSection>
          {:else if rel === 'downstream'}
            <DownstreamSections
              bind:entry={drafts[rel]}
              stored={stored[rel]}
              {part}
              {canEdit}
              bind:generated={() => generated[rel] ?? false, (v) => (generated[rel] = v)}
              {attempted}
              named={part.row.spelling === 'nodes'}
              {serverNow}
              onchanged={() => void load(false)}
            />
          {:else if rel === 'neighbor'}
            <NeighborSections bind:entry={drafts[rel]} stored={stored[rel]} {part} {canEdit} parts={shared.parts} controller={shared.controller} {attempted} named={part.row.spelling === 'nodes'} />
          {/if}
        </section>
      {/if}
    {/each}

    {#if accessPart && drafts[accessPart.row.relation] && stored[accessPart.row.relation]}
      {@const rel = accessPart.row.relation}
      <NodeAccess
        bind:entry={drafts[rel]}
        stored={stored[rel]}
        relation={rel}
        spelling={accessPart.row.spelling}
        {canEdit}
        summary={summaryOf(accessPart)}
        {attempted}
      />
    {/if}
  {/if}
{#if canEdit && detail && (dirtyCount > 0 || edit.saving)}
  <div class="bar dirty" role="region" aria-label="Unsaved changes">
    <span class="count" aria-live="polite">
      {#if edit.saving}Saving.{:else}<strong class="num">{dirtyCount}</strong> unsaved {dirtyCount === 1 ? 'change' : 'changes'}{/if}
      {#if attempted && blocking}<span class="why-not">{blocking}</span>{/if}
    </span>
    <span class="sp"></span>
    <ConfirmButton label="Discard" confirmText="Discard all unsaved changes?" disabled={edit.saving} onconfirm={discard} />
    <button type="button" class="btn primary" disabled={edit.saving} onclick={() => void save()}>{edit.saving ? 'Saving' : 'Save'}</button>
  </div>
{/if}
</div>

<ConfigEditDialogs {edit} />
<HandoverDialog bind:open={handoverOpen} {handover} />

<Modal title="Rename {id}" bind:open={renaming}>
  <form
    class="ld-form"
    onsubmit={(e) => {
      e.preventDefault();
      rename();
    }}
  >
    {#if renameParts.length > 1}
      <div class="ld-field">
        <label class="ld-label" for="rename-of">Which entry</label>
        <select id="rename-of" class="field" bind:value={renameOf}>
          {#each renameParts as p (p.row.relation)}<option value={p.row.relation}>{RELATION_WORD[p.row.relation as Relation]}</option>{/each}
        </select>
      </div>
    {/if}
    <div class="ld-field">
      <label class="ld-label" for="rename-to">New id</label>
      <input id="rename-to" class="field mono" autocomplete="off" spellcheck="false" bind:value={renameTo} aria-invalid={!!renameProblem} />
      {#if renameProblem && renameTo !== id}<p class="ld-err">{renameProblem}</p>{:else}<p class="ld-hint">Every place that names it follows: streams, rules and the other nodes. You see the change before it is saved.</p>{/if}
    </div>
    <button type="submit" hidden aria-hidden="true" tabindex="-1">Rename</button>
  </form>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (renaming = false)}>Cancel</button>
    <span class="sp"></span>
    <button type="button" class="btn primary" disabled={!!renameProblem} onclick={rename}>Review the rename</button>
  {/snippet}
</Modal>

<style>
  .head {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .line {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2) var(--s-3);
  }
  .idl {
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .st.bad {
    font-weight: 500;
  }
  .of {
    margin-left: 4px;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .why {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .addr {
    display: flex;
    align-items: center;
    gap: var(--s-1);
    font-size: 12.5px;
    color: var(--ink-2);
  }
  .facts {
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .acts {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--s-2);
    margin-top: var(--s-2);
  }
  .ib {
    all: unset;
    cursor: pointer;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border-radius: var(--r-control);
    color: var(--ink-3);
  }
  .ib:hover {
    background: var(--frame-bg);
    color: var(--ink);
  }
  .testout {
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--onair);
    background: var(--frame-bg);
    font-size: var(--t-body);
  }
  .testout.bad {
    border-left-color: var(--alarm);
  }
  .np {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .rel-block {
    display: flex;
    flex-direction: column;
  }
  .rel-h {
    margin: var(--s-4) 0 0;
    font-size: var(--t-section);
    font-weight: 600;
  }
  .gone {
    margin: var(--s-5) 0;
    color: var(--ink-2);
  }
  .gone.bad {
    color: var(--alarm);
  }
  .bar {
    position: sticky;
    bottom: 0;
    z-index: 20;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px 10px;
    margin: auto calc(var(--page-pad-x) * -1) -32px;
    padding: 12px var(--page-pad-x);
    border-top: 1px solid var(--line);
    background: var(--surface);
    font-size: 13.5px;
  }
  .bar.dirty {
    box-shadow: 0 -2px 0 color-mix(in srgb, var(--caution) 55%, var(--line));
  }
  .why-not {
    margin-left: var(--s-3);
    color: var(--alarm);
  }
  .sp {
    flex: 1;
  }
</style>
