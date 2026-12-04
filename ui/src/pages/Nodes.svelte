<script lang="ts">
  // Nodes: every other gammity server in one list, whatever it is to this one (an upstream, a
  // downstream, a neighbor in the cluster, or only a dashboard to open), with its state in words and
  // what flows. With a cluster the cluster views (Topology, Jobs, Archives, Balancer, Shared
  // configuration, Settings) are tabs of this page. The list comes over the WebSocket topic `nodes`
  // (latest wins). Entries still written the older way show a banner that converts them through the
  // review dialog; every other write (turn off, remove) goes through it too, nothing is saved unseen.
  import { onMount, untrack } from 'svelte';
  import { api, ApiFailure, errorText } from '../lib/api';
  import { ConfigEdit } from '../lib/configedit.svelte';
  import { int } from '../lib/format';
  import type { ConfigView, NodeRow as NodeRowInfo, NodesConvertResult, NodesOverview, ServerOverview } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { reviewChangesOn } from '../lib/directsave';
  import { live } from '../lib/live.svelte';
  import { maskKeys } from '../lib/link';
  import { nodesTabs } from '../lib/nav';
  import {
    changesText,
    chipCounts,
    editEntry,
    groupRows,
    legacySentence,
    listModels,
    RELATION_HINT,
    RELATION_WORD,
    RELATIONS,
    sectionOf,
    warningsOf,
    type NodeGroup,
    type Relation,
    type RowModel,
  } from '../lib/nodes';
  import { router } from '../lib/router.svelte';
  import { servers } from '../lib/servers.svelte';
  import { stableJson } from '../lib/streamedit';
  import { target } from '../lib/target.svelte';
  import { toasts } from '../lib/toast.svelte';
  import ConfigEditDialogs from '../lib/components/ConfigEditDialogs.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import JoinCodes from '../lib/components/JoinCodes.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import ReviewDialog from '../lib/components/ReviewDialog.svelte';
  import Tabs from '../lib/components/Tabs.svelte';
  import './cluster/cluster.css';
  import ClusterAlign from './ClusterAlign.svelte';
  import ClusterBalancer from './ClusterBalancer.svelte';
  import ClusterDvr from './ClusterDvr.svelte';
  import ClusterJobs from './ClusterJobs.svelte';
  import ClusterSettings from './ClusterSettings.svelte';
  import ClusterShared from './ClusterShared.svelte';
  import ClusterStandby from './ClusterStandby.svelte';
  import ClusterTopology from './ClusterTopology.svelte';
  import AddNodeWizard from './nodes/AddNodeWizard.svelte';
  import MirrorRules from './nodes/MirrorRules.svelte';
  import NodeRow from './nodes/NodeRow.svelte';

  type Obj = Record<string, unknown>;
  const REFRESH_MS = 10_000;

  onMount(() => {
    live.watchNodes();
    live.watchCluster();
    live.watchLink();
    return () => {
      live.unwatchNodes();
      live.unwatchCluster();
      live.unwatchLink();
    };
  });

  // ---- what to show -----------------------------------------------------------------------------

  /** The first paint over REST, before the socket's snapshot. */
  let fetched = $state.raw<NodesOverview | null>(null);
  let failure = $state<string | null>(null);
  async function loadOverview() {
    try {
      fetched = await api.get<NodesOverview>('/nodes');
      failure = null;
    } catch (e) {
      failure = errorText(e);
    }
  }
  $effect(() => {
    void loadOverview();
  });

  const overview = $derived(live.nodes ?? fetched);
  const clustered = $derived(!!(live.configRaw as { cluster?: unknown } | null)?.cluster || overview?.self.cluster === true);
  /** The cluster tab of the address; without a cluster there are no tabs and the list shows. */
  const tab = $derived(clustered ? router.nodesTab : null);
  const tabItems = $derived(nodesTabs(tab, clustered).map((t) => ({ key: t.key, label: t.label, href: t.href })));

  let filter = $state<Relation | null>(null);
  const groups = $derived<NodeGroup[]>(overview ? groupRows(overview.nodes) : []);
  const counts = $derived(chipCounts(groups));
  const usedRelations = $derived(RELATIONS.filter((r) => counts[r] > 0));

  /** The other servers' own numbers (streams, errors) for the nodes that have dashboard access. */
  let summaries = $state.raw(new Map<string, ServerOverview>());
  /** Every server `GET /servers/overview` lists (this one first), for the totals line. */
  let serverRows = $state.raw<ServerOverview[]>([]);
  const wantsSummary = $derived((overview?.nodes ?? []).some((n) => n.manage?.url || n.relation === 'managed'));
  $effect(() => {
    if (!wantsSummary || tab !== null) return;
    let alive = true;
    const load = async () => {
      try {
        const rows = await api.get<ServerOverview[]>('/servers/overview');
        if (alive) {
          serverRows = rows;
          summaries = new Map(rows.filter((r) => !r.local && r.name).map((r) => [r.name as string, r]));
        }
      } catch {
        // The columns stay as they were; the list itself does not depend on them.
      }
    };
    void load();
    const timer = window.setInterval(() => void load(), REFRESH_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  });

  // The zones the neighbors are in, with a filter when there are several.
  const zones = $derived.by(() => {
    const by = new Map<string, number>();
    for (const n of overview?.nodes ?? []) if (n.relation === 'neighbor' && n.zone) by.set(n.zone, (by.get(n.zone) ?? 0) + 1);
    return [...by.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([name, count]) => ({ name, count }));
  });
  let zoneFilter = $state('');
  const zoneShown = $derived(zoneFilter !== '' && zones.some((z) => z.name === zoneFilter) ? zoneFilter : '');
  const models = $derived(listModels(overview, filter, summaries).filter((m) => zoneShown === '' || m.rows.some((r) => r.zone === zoneShown)));

  /** One line over every server this dashboard knows: how many, how many streams are online and with errors, viewers. */
  const totals = $derived.by(() => {
    if (serverRows.length < 2) return null;
    const up = serverRows.filter((r) => r.reachable);
    return {
      servers: serverRows.length,
      down: serverRows.length - up.length,
      streams: up.reduce((n, r) => n + (r.streams_total ?? 0), 0),
      onair: up.reduce((n, r) => n + (r.streams_onair ?? 0), 0),
      errors: up.reduce((n, r) => n + (r.streams_error ?? 0), 0),
      sessions: up.reduce((n, r) => n + (r.sessions ?? 0), 0),
    };
  });
  const standby = $derived(live.cluster?.overview?.standby ?? null);
  const linkId = $derived(overview?.self.link_id ?? live.link?.id ?? null);
  const refusals = $derived(live.link?.refusals ?? []);
  const derivedWarnings = $derived(live.link?.derived_warnings ?? []);
  const upstreamIds = $derived((overview?.nodes ?? []).filter((n) => n.relation === 'upstream').map((n) => n.id));
  const edit = new ConfigEdit();
  /** Bumped when the wizard closes, so the lists of join codes load again. */
  let codesSeq = $state(0);
  const warnings = $derived(warningsOf(overview));
  const legacy = $derived(legacySentence(overview?.legacy));
  const taken = $derived({
    all: (overview?.nodes ?? []).map((n) => n.id),
    upstream: (overview?.nodes ?? []).filter((n) => n.relation === 'upstream' || n.relation === 'neighbor').map((n) => n.id),
    downstream: (overview?.nodes ?? []).filter((n) => n.relation === 'downstream' || n.relation === 'neighbor').map((n) => n.id),
    neighbor: (overview?.nodes ?? []).filter((n) => n.relation === 'neighbor').map((n) => n.id),
  });

  const CONTEXT: Record<string, string> = {
    list: 'The other gammity servers: what they are to this one, their state and what flows.',
    topology: 'Groups, nodes and the streams that flow through them.',
    jobs: 'What the scheduler placed and where it runs.',
    dvr: 'Archive copies per stream and node.',
    balancer: 'How viewers are spread over the delivery nodes.',
    align: 'Channels that play at the same moment on several servers.',
    shared: 'Shared configuration: what the nodes take from the controller, and what stays local.',
    settings: 'Nodes, groups, scheduler, balancer and standby.',
  };

  // ---- row actions ---------------------------------------------------------------------------------

  let busy = $state<string | null>(null);
  let adding = $state(false);
  $effect(() => {
    if (!adding) untrack(() => (codesSeq += 1));
  });

  /** Shows the other server's dashboard in this one (the server switcher does the same). */
  async function openDashboard(model: RowModel) {
    await servers.select(model.id);
    if (servers.needsToken) {
      toasts.show('warn', `Choose ${model.title} in the server switcher to enter its API token.`);
      return;
    }
    if (servers.error) {
      toasts.show('bad', servers.error);
      return;
    }
    window.location.hash = '#/overview';
  }

  async function maintenance(model: RowModel, on: boolean) {
    busy = model.id;
    try {
      await api.post(`/cluster/nodes/${encodeURIComponent(model.id)}/${on ? 'drain' : 'undrain'}`);
      toasts.show(
        'ok',
        on
          ? `Node ${model.id} is in maintenance: its jobs and the streams that take their input from it move away, a few at a time.`
          : `Maintenance of ${model.id} ended: it takes jobs again and streams return to it gradually.`,
      );
    } catch (e) {
      toasts.show('bad', `Node ${model.id}: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  async function rotate(row: NodeRowInfo) {
    try {
      await api.post(`/nodes/${encodeURIComponent(row.id)}/rotate?relation=${row.relation}`);
      toasts.show('ok', `The key of ${row.relation} ${row.id} is being rotated. Both servers switch by themselves.`, 8000);
    } catch (e) {
      toasts.show('bad', `Rotating the key of ${row.id}: ${errorText(e)}`, 9000);
    }
  }

  // ---- a change of one entry: always through the review dialog ---------------------------------------

  interface Pending {
    title: string;
    verb: string;
    rev: string;
    body: Obj;
    before: string;
    after: string;
    /** Builds the same change again on a newer config after a conflict. */
    redo: () => Promise<void>;
  }
  let pending = $state<Pending | null>(null);
  let reviewing = $state(false);
  let saving = $state(false);

  async function reviewEntry(title: string, row: NodeRowInfo, change: { remove: true } | { enabled: boolean }) {
    let reply;
    try {
      reply = await api.read<ConfigView>('/config');
    } catch (e) {
      toasts.show('bad', errorText(e), 9000);
      return;
    }
    const config = (reply.data.config ?? {}) as Obj;
    const next = editEntry(config, row, change);
    if (!next) {
      toasts.show('warn', `${row.name ?? row.id} is no longer in the configuration, or cannot be changed this way.`, 9000);
      return;
    }
    pending = {
      title,
      verb: 'Save',
      rev: reply.data.status.revision,
      body: next,
      before: stableJson(maskKeys(sectionOf(config, row.spelling) ?? []), 2),
      after: stableJson(maskKeys(sectionOf(next, row.spelling) ?? []), 2),
      redo: () => reviewEntry(title, row, change),
    };
    reviewing = true;
  }

  /**
   * Adds an entry to `nodes` (a managed server, an upstream entered by hand). With review on it opens
   * the review dialog and the wizard closes; otherwise the entry is written at once.
   */
  async function saveEntry(entry: Obj, title: string): Promise<{ error?: string; review?: boolean }> {
    let reply;
    try {
      reply = await api.read<ConfigView>('/config');
    } catch (e) {
      return { error: errorText(e) };
    }
    const config = (reply.data.config ?? {}) as Obj;
    const before = Array.isArray(config.nodes) ? (config.nodes as Obj[]) : [];
    const next: Obj = { ...config, nodes: [...before, entry] };
    const change: Pending = {
      title,
      verb: 'Add',
      rev: reply.data.status.revision,
      body: next,
      before: stableJson(maskKeys(before), 2),
      after: stableJson(maskKeys([...before, { ...entry, ...(entry.token ? { token: '(new token)' } : {}) }]), 2),
      redo: () => saveEntry(entry, title).then(() => undefined),
    };
    if (reviewChangesOn()) {
      pending = change;
      reviewing = true;
      return { review: true };
    }
    try {
      await api.change('PUT', '/config', change.rev, next);
    } catch (e) {
      return { error: errorText(e) };
    }
    toasts.show('ok', 'Saved.');
    await loadOverview();
    return {};
  }

  const turnOff = (row: NodeRowInfo, on: boolean) => reviewEntry(`${on ? 'Turn on' : 'Turn off'} ${row.relation} ${row.id}`, row, { enabled: on });
  const remove = (row: NodeRowInfo) => reviewEntry(`Remove ${row.relation} ${row.id}`, row, { remove: true });

  async function confirm() {
    const p = pending;
    if (!p) return;
    saving = true;
    try {
      await api.change('PUT', '/config', p.rev, p.body);
      reviewing = false;
      pending = null;
      toasts.show('ok', 'Saved.');
      await loadOverview();
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        toasts.show('warn', 'The configuration changed in the meantime. Review the change again against the latest version.', 9000);
        await p.redo();
      } else {
        reviewing = false;
        toasts.show('bad', errorText(e), 9000);
      }
    } finally {
      saving = false;
    }
  }

  // ---- converting the older spelling ----------------------------------------------------------------

  let conversion = $state.raw<NodesConvertResult | null>(null);
  let converting = $state(false);
  let convertOpen = $state(false);

  /** Asks what the conversion would change and opens the review of it. Nothing is written yet. */
  async function previewConversion() {
    converting = true;
    try {
      conversion = await api.post<NodesConvertResult>('/nodes/convert?preview=1');
      convertOpen = true;
    } catch (e) {
      toasts.show('bad', errorText(e), 9000);
    } finally {
      converting = false;
    }
  }

  async function convert() {
    saving = true;
    try {
      await api.change('POST', '/nodes/convert', live.config?.revision ?? '', {});
      convertOpen = false;
      conversion = null;
      toasts.show('ok', 'Converted. Every server is now written as a node.');
      await Promise.all([loadOverview(), servers.refresh()]);
    } catch (e) {
      convertOpen = false;
      if (e instanceof ApiFailure && e.status === 409 && e.code === 'revision_conflict') {
        toasts.show('warn', 'The configuration changed in the meantime. Review the conversion again.', 9000);
        await previewConversion();
      } else {
        toasts.show('bad', errorText(e), 9000);
      }
    } finally {
      saving = false;
    }
  }

  const noun = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
</script>

{#snippet tabsRow()}
  <Tabs items={tabItems} current={tab ?? 'nodes'} href={(k) => (k === 'nodes' ? '#/nodes' : `#/nodes/${k}`)} label="Nodes sections" />
{/snippet}

<PageHeader title="Nodes" context={CONTEXT[tab ?? 'list']} tabs={clustered ? tabsRow : undefined} />

{#if tab === 'topology'}
  <ClusterTopology />
{:else if tab === 'jobs'}
  <ClusterJobs />
{:else if tab === 'dvr'}
  <ClusterDvr />
{:else if tab === 'balancer'}
  <ClusterBalancer />
{:else if tab === 'align'}
  <ClusterAlign />
{:else if tab === 'shared'}
  <ClusterShared />
{:else if tab === 'settings'}
  <ClusterSettings />
{:else}
  <div class="pg">
    {#if !overview}
      {#if failure}<p class="cl-note bad" role="alert">{failure}</p>{:else}<p class="cl-wait" aria-busy="true">Loading the nodes.</p>{/if}
    {:else}
      {#if legacy && auth.canAdmin}
        <div class="legacy" role="status">
          <span>{legacy}</span>
          <button type="button" class="btn small" disabled={converting} onclick={() => void previewConversion()}>Convert</button>
        </div>
      {/if}

      {#if warnings.length > 0 || derivedWarnings.length > 0}
        <ul class="cl-note" aria-label="Warnings">
          {#each [...warnings, ...derivedWarnings] as w (w)}<li>{w}</li>{/each}
        </ul>
      {/if}

      {#if standby}<ClusterStandby {standby} />{/if}

      {#if groups.length === 0}
        <EmptyState art="cluster" title="No other servers yet." text="Nodes are the other gammity servers: take channels from one, let one take yours, run several as one cluster, or open their dashboards from here.">
          {#if auth.canAdmin}<button type="button" class="btn primary" onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add node</button>{/if}
        </EmptyState>
      {:else}
        <div class="bar">
          <div class="chips" role="group" aria-label="Show nodes of a relation">
            <button type="button" class="chip" aria-pressed={filter === null} onclick={() => (filter = null)}>All <span class="n">{groups.length}</span></button>
            {#each usedRelations as r (r)}
              <button type="button" class="chip" aria-pressed={filter === r} title={RELATION_HINT[r]} onclick={() => (filter = filter === r ? null : r)}>
                {RELATION_WORD[r]} <span class="n">{counts[r]}</span>
              </button>
            {/each}
          </div>
          {#if auth.canAdmin}<button type="button" class="btn primary" onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add node</button>{/if}
        </div>
        {#if zones.length > 1}
          <div class="zones">
            <p class="t-meta">{zones.length} zones: {zones.map((z) => `${z.name} (${z.count} ${z.count === 1 ? 'node' : 'nodes'})`).join(', ')}.</p>
            <div class="seg" role="group" aria-label="Show nodes of a zone">
              <button type="button" aria-pressed={zoneShown === ''} onclick={() => (zoneFilter = '')}>All</button>
              {#each zones as z (z.name)}<button type="button" aria-pressed={zoneShown === z.name} onclick={() => (zoneFilter = z.name)}>{z.name}</button>{/each}
            </div>
          </div>
        {/if}
        {#if totals}
          <p class="sum num" role="status" data-totals>
            {totals.servers} {totals.servers === 1 ? 'server' : 'servers'}{#if totals.down > 0}, <span class="cl-bad">{totals.down} unreachable</span>{/if}.
            {int(totals.onair)} of {int(totals.streams)} streams online{#if totals.errors > 0}, <span class="cl-bad">{int(totals.errors)} with errors</span>{/if},
            {int(totals.sessions)} sessions.
          </p>
        {/if}
        <ul class="list" aria-label="Nodes">
          {#each models as model (model.key)}
            <NodeRow
              {model}
              canAdmin={auth.canAdmin}
              canOperate={auth.canOperate}
              busy={busy === model.id}
              shown={target.name === model.id}
              onopen={(m) => void openDashboard(m)}
              onmaintenance={(m, on) => void maintenance(m, on)}
              onrotate={(r) => void rotate(r)}
              onturnoff={(r, on) => void turnOff(r, on)}
              onremove={(r) => void remove(r)}
            />
          {/each}
        </ul>
        {#if !auth.canAdmin}<p class="t-meta cl-none">Your role can look at the nodes{auth.canOperate ? ' and put neighbors in maintenance' : ''}, not change them.</p>{/if}
      {/if}

      {#if linkId}<p class="t-meta idline">Link id of this server <strong class="mono">{linkId}</strong>. The other servers sign their requests to it.</p>{/if}

      <MirrorRules {edit} upstreams={upstreamIds} canEdit={auth.canAdmin} orphans />

      {#if refusals.length > 0}
        <details class="refusals">
          <summary>Refused requests since the start</summary>
          <ul>
            {#each refusals as r (r.reason)}<li><span class="mono">{r.reason}</span> <span class="num">{int(r.count)}</span></li>{/each}
          </ul>
        </details>
      {/if}

      {#if auth.canAdmin}
        <JoinCodes kind="link" refresh={codesSeq} heading="Join codes for new peers" />
        {#if clustered}<JoinCodes kind="cluster" refresh={codesSeq} heading="Join codes for new nodes" />{/if}
      {/if}
    {/if}
  </div>
{/if}

<ConfigEditDialogs {edit} />
<AddNodeWizard bind:open={adding} {clustered} {taken} {overview} onsave={saveEntry} />

{#snippet entryNote()}
  <p class="t-small">Keys are never shown here.</p>
{/snippet}
<ReviewDialog
  bind:open={reviewing}
  title={pending?.title ?? 'Review the change'}
  before={pending?.before ?? ''}
  after={pending?.after ?? ''}
  verb={pending?.verb ?? 'Save'}
  planPath="/config/plan"
  planBody={() => pending?.body}
  {saving}
  note={entryNote}
  onconfirm={() => void confirm()}
/>

{#snippet conversionNote()}
  {#if conversion}
    {@const m = conversion.moved}
    <p class="t-small">
      Moves {[
        m.upstreams > 0 ? noun(m.upstreams, 'upstream', 'upstreams') : '',
        m.downstreams > 0 ? noun(m.downstreams, 'downstream', 'downstreams') : '',
        m.neighbors > 0 ? noun(m.neighbors, 'neighbor', 'neighbors') : '',
        m.managed > 0 ? noun(m.managed, 'managed server', 'managed servers') : '',
        m.manage > 0 ? `${noun(m.manage, 'dashboard access', 'dashboard accesses')} onto their nodes` : '',
        m.takes > 0 ? `${noun(m.takes, 'mirror rule', 'mirror rules')} into the upstream it belongs to` : '',
      ]
        .filter(Boolean)
        .join(', ')}. The result resolves to the same servers as now{conversion.lossless ? '.' : ', except as noted below.'}
    </p>
    {#if conversion.notes.length > 0}
      <ul class="t-small notes" aria-label="What stays as it is">
        {#each conversion.notes as n (n.path)}<li><span class="mono">{n.path}</span>: {n.message}</li>{/each}
      </ul>
    {/if}
    {#if !conversion.lossless}<p class="t-small cl-bad">The converted configuration would not resolve to the same servers, so it is not saved.</p>{/if}
  {/if}
{/snippet}
<ReviewDialog
  bind:open={convertOpen}
  title="Convert to nodes"
  before={changesText(conversion?.changes ?? [], 'before')}
  after={changesText(conversion?.changes ?? [], 'after')}
  verb="Convert"
  {saving}
  note={conversionNote}
  blocked={conversion?.lossless === false}
  onconfirm={() => void convert()}
/>

<style>
  .legacy {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
    padding: var(--s-3) var(--s-4);
    border-left: 3px solid var(--navy);
    background: var(--frame-bg);
    font-size: var(--t-body);
  }
  .bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: var(--s-2);
  }
  .list {
    display: grid;
    grid-template-columns: 2.25rem minmax(0, 1fr) 13.5rem 13.5rem auto;
    margin: 0;
    padding: 0;
    border-top: 1px solid var(--line);
  }
  @media (max-width: 1100px) {
    .list {
      display: block;
    }
  }
  .zones {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  .zones p,
  .idline {
    margin: 0;
  }
  .sum {
    margin: 0;
    font-size: var(--t-body);
    color: var(--ink-2);
  }
  .refusals ul {
    margin: var(--s-2) 0 0;
    padding-left: var(--s-4);
  }
  .refusals summary {
    cursor: pointer;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .notes {
    margin: var(--s-2) 0 0;
    padding-left: var(--s-4);
  }
  .cl-bad {
    color: var(--alarm);
  }
</style>
