<script lang="ts">
  // Cluster: the shared configuration (task 15.3). Per scope (the whole cluster and every group) a
  // checklist of sections with "shared / local", the parts every node gets, and per stream where its
  // config comes from on this node. Saving changes `cluster.sync` / `cluster.groups[].sync` through
  // the usual review dialog (the diff of `cluster` and the server's plan, then `PUT /config` with the
  // revision the edits started from); only the controller accepts it. While edits are open the
  // config and its revision are frozen: the 5 s refresh only updates the live view.
  import { api, ApiFailure, errorText, type ControllerRef } from '../lib/api';
  import type { ConfigView, SharedSync } from '../lib/api-types';
  import ReadOnlyNote from '../lib/components/ReadOnlyNote.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import { live } from '../lib/live.svelte';
  import { shortRevision } from '../lib/format';
  import MoreOptions from '../lib/form/MoreOptions.svelte';
  import { DEFAULT_SECTIONS, scopeChoiceOf, scopeChoices, scopeEditable, withScopeChoice, type Component, type ScopeChoice } from '../lib/sharing';
  import '../pages/nodes/nodepage.css';
  import { stableJson } from '../lib/streamedit';
  import { toasts } from '../lib/toast.svelte';

  const REFRESH_MS = 5_000;

  /** The sections that can be shared whole (docs/cluster.md, Shared configuration). */
  const SECTIONS = [
    'auth',
    'users',
    'api_tokens',
    'epg',
    'monitoring',
    'streams',
    'multiplexes',
    'adapters',
    'softcam',
    'cas',
    'descramble',
    'transcoders',
    'transcode_profiles',
    'logging',
    'ui',
    'rtmp',
  ];

  interface Part {
    scope: string;
    section: string;
    key: string;
  }
  interface NodeParts {
    id: string;
    parts: Part[];
    components?: Component[];
    problems?: string[];
  }
  interface SharedView {
    status: SharedSync;
    controller?: string | null;
    is_controller: boolean;
    state?: { rev?: { term: number; seq: number } | null; controller?: string } | null;
    nodes: NodeParts[];
    storage_error?: string | null;
  }
  interface Sync {
    share?: string[];
    exclude?: string[];
    /** Fields of the shared streams every node keeps for itself. */
    own?: string[];
  }
  interface Group {
    id: string;
    nodes: string[];
    sync?: Sync | null;
  }
  interface StreamCfg {
    id: string;
    tags?: string[];
  }
  interface ConfigShape {
    cluster?: { id: string; sync?: Sync | null; groups?: Group[] };
    streams?: StreamCfg[];
    [key: string]: unknown;
  }

  let view = $state<SharedView | null>(null);
  let config = $state<ConfigShape | null>(null);
  let revision = $state('');
  let failure = $state<string | null>(null);
  /** Edited share lists per scope (`*` or a group id); absent: unchanged. */
  let edits = $state<Record<string, string[]>>({});
  /** Edited `own` lists per scope; absent: unchanged. */
  let ownEdits = $state<Record<string, string[]>>({});
  let busy = $state(false);
  let reviewing = $state(false);
  let conflict = $state<{ revision: string | null } | null>(null);
  /** The controller a node names when it refuses a change of shared config. */
  let notController = $state<ControllerRef | null>(null);
  const editable = $derived(live.canEditConfig);
  const editing = $derived(Object.keys(edits).length > 0 || Object.keys(ownEdits).length > 0);

  async function refresh() {
    try {
      view = await api.get<SharedView>('/cluster/shared');
      const reply = await api.read<ConfigView>('/config');
      // The config and its revision the edits started from stay as they are while edits are open.
      if (!editing) {
        config = reply.data.config as ConfigShape;
        revision = reply.data.status.revision;
      }
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }

  $effect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), REFRESH_MS);
    return () => window.clearInterval(timer);
  });

  const scopes = $derived.by(() => {
    const c = config?.cluster;
    if (!c) return [];
    return [
      { id: '*', label: 'Whole cluster', nodes: [] as string[], share: c.sync?.share ?? [], own: c.sync?.own ?? [] },
      ...(c.groups ?? []).map((g) => ({ id: g.id, label: `Group ${g.id}`, nodes: g.nodes, share: g.sync?.share ?? [], own: g.sync?.own ?? [] })),
    ];
  });

  function shareOf(scope: string, base: string[]): string[] {
    return edits[scope] ?? base;
  }
  const ownOf = (scope: string, base: string[]): string[] => ownEdits[scope] ?? base;

  /** The components, as the API describes them (one table in Rust): the rows of every scope. */
  const table = $derived<Component[]>((view?.nodes.find((n) => (n.components ?? []).length > 0)?.components ?? []).filter(scopeEditable));

  function choose(scope: { id: string; share: string[]; own: string[] }, c: Component, choice: ScopeChoice) {
    const next = withScopeChoice(c, shareOf(scope.id, scope.share), ownOf(scope.id, scope.own), choice);
    edits = { ...edits, [scope.id]: next.share };
    ownEdits = { ...ownEdits, [scope.id]: next.own };
    conflict = null;
    notController = null;
  }

  /** `shared` when the list shares the whole section, `part` when only parts of it, `none` for `:none`. */
  function stateOf(list: string[], section: string): 'shared' | 'part' | 'none' | 'local' {
    if (list.includes(section) || (list.includes('defaults') && DEFAULT_SECTIONS.includes(section) && !list.includes(`${section}:none`))) return 'shared';
    if (list.includes(`${section}:none`)) return 'none';
    if (list.some((s) => s.startsWith(`${section}.`) || s.startsWith(`${section}:`))) return 'part';
    return 'local';
  }

  function toggle(scope: string, base: string[], section: string, shared: boolean) {
    let list = [...shareOf(scope, base)].filter((s) => s !== section && s !== `${section}:none`);
    if (shared) list = [...list.filter((s) => !s.startsWith(`${section}.`) && !s.startsWith(`${section}:`)), section];
    // A section "defaults" stands for is switched off by naming it as off.
    else if (list.includes('defaults') && DEFAULT_SECTIONS.includes(section)) list.push(`${section}:none`);
    edits = { ...edits, [scope]: list };
    conflict = null;
    notController = null;
  }

  /** The config with the edited sync lists. */
  function edited(): ConfigShape | null {
    if (!config?.cluster) return null;
    const next: ConfigShape = JSON.parse(JSON.stringify(config));
    const c = next.cluster!;
    for (const scope of new Set([...Object.keys(edits), ...Object.keys(ownEdits)])) {
      const holder = scope === '*' ? c : (c.groups ?? []).find((x) => x.id === scope);
      if (!holder) continue;
      const sync: Sync = { ...(holder.sync ?? {}) };
      if (scope in edits) sync.share = edits[scope];
      if (scope in ownEdits) sync.own = ownEdits[scope];
      if (!sync.share?.length) delete sync.share;
      if (!sync.own?.length) delete sync.own;
      if (Object.keys(sync).length > 0) holder.sync = sync;
      else delete holder.sync;
    }
    return next;
  }

  /** The `cluster` section as stored and as the edits would write it: the review diff. */
  const before = $derived(stableJson(config?.cluster ?? {}, 2));
  const after = $derived(stableJson(edited()?.cluster ?? {}, 2));

  async function save() {
    const next = edited();
    if (!next) return;
    busy = true;
    try {
      await api.change('PUT', '/config', revision, next);
      toasts.show('ok', 'Shared configuration saved.');
      edits = {};
      ownEdits = {};
      conflict = null;
      notController = null;
      reviewing = false;
      await refresh();
    } catch (e) {
      reviewing = false;
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        conflict = { revision: e.revision };
      } else if (e instanceof ApiFailure && e.code === 'not_controller') {
        notController = e.controller ?? {};
      } else {
        toasts.show('bad', errorText(e));
      }
    } finally {
      busy = false;
    }
  }

  /** Loads the latest config and keeps the edited share lists on top of it, then reviews again. */
  async function reapply() {
    try {
      const reply = await api.read<ConfigView>('/config');
      config = reply.data.config as ConfigShape;
      revision = reply.data.status.revision;
      conflict = null;
      toasts.show('ok', `Reloaded revision ${shortRevision(revision)}. Review the change against it.`);
      reviewing = true;
    } catch (e) {
      toasts.show('bad', `Could not reload: ${errorText(e)}`);
    }
  }

  function discard() {
    edits = {};
    ownEdits = {};
    conflict = null;
    notController = null;
    void refresh();
  }

  const ownParts = $derived(view?.nodes.find((n) => n.id === config?.cluster?.id)?.parts ?? []);

  function glob(pattern: string, text: string): boolean {
    const re = new RegExp(`^${pattern.split('*').map((p) => p.replace(/[.+?^${}()|[\]\\]/g, '\\$&')).join('.*')}$`);
    return re.test(text);
  }

  function chooses(key: string, s: StreamCfg): boolean {
    const [head, ...excepts] = key.split('!');
    const hit = (sel: string) => {
      const [k, v] = sel.split('=');
      return k === 'tag' ? (s.tags ?? []).includes(v) : glob(v ?? '', s.id);
    };
    const only = head.split(':')[1];
    if (only && !hit(only)) return false;
    return !excepts.some(hit);
  }

  /** Where a stream's config comes from on this node: `group X`, `the cluster`, or local. */
  function originOf(s: StreamCfg): string | null {
    const p = ownParts.find((x) => x.section === 'streams' && chooses(x.key, s));
    if (!p) return null;
    return p.scope === '*' ? 'the cluster' : `group ${p.scope}`;
  }

  const rev = (r?: { term: number; seq: number } | null) => (r ? `${r.term}.${r.seq}` : '-');
</script>

<div class="pg">
  <ReadOnlyNote />
  {#if failure}<p class="bad">{failure}</p>{/if}
  {#if view}
    <p class="sum" role="status">
      Controller: <strong>{view.controller ?? 'none'}</strong>{#if view.is_controller} (this node){/if}.
      Applied revision {rev(view.status.applied)}{#if view.status.committed}, committed {rev(view.status.committed)}{/if}.
      {#if !view.status.enabled}Nothing is shared.{/if}
    </p>
    {#if view.status.out_of_sync}
      <div class="panel warn" role="alert">
        <strong>Out of sync.</strong> This node refused shared revision {rev(view.status.refused)} and runs its last good config:
        <ul>
          {#each view.status.problems ?? [] as p}<li>{p}</li>{/each}
        </ul>
      </div>
    {/if}
    {#if view.storage_error}<p class="bad">{view.storage_error}</p>{/if}
  {/if}

  {#each scopes as scope (scope.id)}
    {@const list = shareOf(scope.id, scope.share)}
    {@const own = ownOf(scope.id, scope.own)}
    <section class="panel" data-scope={scope.id}>
      <h2>{scope.label}{#if scope.nodes.length}<span class="muted"> ({scope.nodes.join(', ')})</span>{/if}</h2>
      {#if scope.id === '*'}
        <p class="muted intro">What every node takes from the cluster. A node can take less on its own page, never more.</p>
      {/if}
      <div class="np-fields">
        {#each table as c (c.id)}
          {@const cur = scopeChoiceOf(c, list, own)}
          <div class="np-row" role="group" aria-labelledby="sc-{scope.id}-{c.id}" data-component={c.id} data-choice={cur}>
            <div class="ld-field">
              <span class="ld-label" id="sc-{scope.id}-{c.id}">{c.label}</span>
              <p class="ld-hint">{cur === 'part' ? 'Part of it is shared. Single sections are under More options.' : (scopeChoices(c).find((x) => x.key === cur)?.hint ?? '')}</p>
            </div>
            <div class="seg" role="group" aria-label="{c.label} for {scope.label.toLowerCase()}">
              {#each scopeChoices(c) as ch (ch.key)}
                <button type="button" aria-pressed={cur === ch.key} disabled={!editable || busy} title={ch.hint} onclick={() => choose(scope, c, ch.key)}>{ch.label}</button>
              {/each}
            </div>
          </div>
        {/each}
      </div>
      <MoreOptions label="Single sections" storageKey="cluster-shared-sections">
        <div class="grid">
          {#each SECTIONS as section}
            {@const st = stateOf(list, section)}
            <label class="item">
              <input type="checkbox" checked={st === 'shared'} disabled={!editable || busy} onchange={(e) => toggle(scope.id, scope.share, section, e.currentTarget.checked)} />
              <span>{section}</span>
              <span class="tag">{st === 'shared' ? 'shared' : st === 'part' ? 'in part' : st === 'none' ? 'local (forced)' : 'local'}</span>
            </label>
          {/each}
        </div>
        {#if list.some((s) => s.includes('.') || s.includes(':'))}
          <p class="muted">Parts: {list.filter((s) => s.includes('.') || s.includes(':')).join(', ')}</p>
        {/if}
      </MoreOptions>
    </section>
  {/each}

  {#if conflict}
    <div class="panel warn" role="alert">
      <strong>The configuration changed since you started editing</strong>
      <p>
        Someone else saved a change{conflict.revision ? ` (revision ${shortRevision(conflict.revision)})` : ''}, or the file was edited on disk.
        Nothing was saved.
      </p>
      <div class="actions">
        <button type="button" class="btn primary" onclick={() => void reapply()}>Reload and re-apply</button>
        <button type="button" class="btn" onclick={() => (conflict = null)}>Keep editing</button>
      </div>
    </div>
  {/if}
  {#if notController}
    <div class="panel warn" role="alert">
      <strong>Only the controller changes shared config.</strong>
      This node refused the change{notController.id ? `; the controller is ${notController.id}` : ''}.
      {#if notController.api_url}<a href={notController.api_url} target="_blank" rel="noopener">Open the controller's dashboard</a>.{/if}
    </div>
  {/if}
  {#if editable && editing}
    <div class="actions">
      <button type="button" class="btn primary" disabled={busy} onclick={() => (reviewing = true)}>Review and save</button>
      <button type="button" class="btn" disabled={busy} onclick={discard}>Discard</button>
    </div>
  {/if}
  <ReviewDialog
    bind:open={reviewing}
    title="Review the shared configuration"
    {before}
    {after}
    planPath="/config/plan"
    planBody={edited}
    saving={busy}
    onconfirm={() => void save()}
  />

  {#if view}
    <section class="panel">
      <h2>Shared parts per node</h2>
      <table class="tbl">
        <thead><tr><th>Node</th><th>Parts (scope)</th></tr></thead>
        <tbody>
          {#each view.nodes as n (n.id)}
            <tr>
              <td class="mono">{n.id}</td>
              <td>
                {#if n.problems?.length}<span class="bad">{n.problems.join('; ')}</span>
                {:else if n.parts.length}{n.parts.map((p) => `${p.key} (${p.scope === '*' ? 'cluster' : p.scope})`).join(', ')}
                {:else}<span class="muted">nothing shared</span>{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </section>
  {/if}

  {#if config?.streams?.length}
    <section class="panel">
      <h2>Streams on this node</h2>
      <table class="tbl">
        <thead><tr><th>Stream</th><th>Config</th></tr></thead>
        <tbody>
          {#each config.streams as s (s.id)}
            {@const origin = originOf(s)}
            <tr>
              <td class="mono">{s.id}</td>
              <td>{#if origin}<span class="tag">shared via {origin}</span>{:else}<span class="tag muted">local</span>{/if}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </section>
  {/if}
</div>

<style>
  .sum {
    font-size: 14.5px;
  }
  .bad {
    color: var(--alarm);
  }
  .muted {
    color: var(--muted);
  }
  .panel {
    margin-top: 16px;
    padding: 12px 16px;
  }
  .warn {
    border-left: 3px solid var(--alarm);
  }
  h2 {
    font-size: 15px;
    margin: 0 0 8px;
  }
  .intro {
    margin: 0 0 12px;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 6px 16px;
  }
  .item {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13.5px;
  }
  .actions {
    display: flex;
    gap: 8px;
    margin-top: 16px;
  }
</style>
