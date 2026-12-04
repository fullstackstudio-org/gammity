<script lang="ts">
  // Cluster, Jobs: what the scheduler placed (ingest, transcode and record jobs), where each runs or
  // why it waits, the share of each node, and the moves. Move, maintenance (drain) and rebalance show a preview
  // first: the server plans a move or rebalance with `?preview=1` and changes nothing; a drain is
  // previewed as the list of jobs the node holds. "Recent moves" are the moves this page saw while
  // it was open (the server keeps no history), including the ones made here. Controller only: the
  // server refuses the others and the page says where the controller is.
  import { untrack } from 'svelte';
  import { api, ApiFailure, errorText } from '../lib/api';
  import type { ClusterJobView, ClusterMove, ClusterMoves } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { encodingText, JOB_KIND_TEXT, jobStateText, MOVE_CAUSE_TEXT, pendingText, toneOf } from '../lib/cluster';
  import { clockShort, duration } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import '../lib/stack-table.css';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import './cluster/cluster.css';

  const jobs = $derived(live.cluster?.jobs ?? null);
  const overview = $derived(live.cluster?.overview ?? null);
  const MAX_SEEN = 40;

  /** A move this page saw or made. */
  interface Seen {
    at: number;
    job: string;
    from: string | null;
    to: string;
    cause: string;
  }
  let seen = $state<Seen[]>([]);
  let lastNode = new Map<string, string | null>();
  let primed = false;

  // Moves the page sees: a job whose node changed between two updates.
  $effect(() => {
    const list = jobs?.jobs;
    if (!list) return;
    untrack(() => {
      const next = new Map<string, string | null>();
      const found: Seen[] = [];
      for (const j of list) {
        next.set(j.id, j.node ?? null);
        const before = lastNode.get(j.id);
        if (primed && before !== undefined && before !== (j.node ?? null) && j.node) {
          found.push({ at: Date.now(), job: j.id, from: before, to: j.node, cause: 'seen' });
        }
      }
      lastNode = next;
      primed = true;
      if (found.length > 0) seen = [...found, ...seen].slice(0, MAX_SEEN);
    });
  });

  // ---- preview and apply ---------------------------------------------------------------------

  interface Plan {
    kind: 'rebalance' | 'move' | 'drain';
    title: string;
    moves: ClusterMove[];
    /** The call that applies it. */
    apply: () => Promise<ClusterMoves | unknown>;
    empty: string;
  }
  let plan = $state<Plan | null>(null);
  let busy = $state(false);
  /** Open move editor: job id and chosen target ('' = best candidate). */
  let moving = $state<{ job: string; to: string } | null>(null);

  function refused(e: unknown): string {
    if (e instanceof ApiFailure && e.code === 'not_controller') {
      return `Only the controller moves jobs${e.controller?.id ? `; it is ${e.controller.id}` : ''}.`;
    }
    return errorText(e);
  }

  async function previewRebalance() {
    busy = true;
    try {
      const r = await api.post<ClusterMoves>('/cluster/rebalance?preview=1');
      plan = {
        kind: 'rebalance',
        title: 'Rebalance',
        moves: r.moves,
        empty: 'The groups are already even: nothing would move.',
        apply: () => api.post<ClusterMoves>('/cluster/rebalance'),
      };
    } catch (e) {
      toasts.show('bad', `Rebalance: ${refused(e)}`);
    } finally {
      busy = false;
    }
  }

  async function previewMove(job: string, to: string) {
    busy = true;
    const path = `/cluster/jobs/${encodeURIComponent(job)}/move`;
    const body = to ? { to } : undefined;
    try {
      const r = await api.post<ClusterMoves>(`${path}?preview=1`, body);
      plan = {
        kind: 'move',
        title: `Move ${job}`,
        moves: r.moves,
        empty: 'Nothing would change.',
        apply: () => api.post<ClusterMoves>(path, body),
      };
    } catch (e) {
      toasts.show('bad', `Move ${job}: ${refused(e)}`);
    } finally {
      busy = false;
    }
  }

  function previewDrain(node: string) {
    const held = (jobs?.jobs ?? []).filter((j) => j.node === node);
    plan = {
      kind: 'drain',
      title: `Maintenance of ${node}`,
      moves: held.map((j) => ({ job: j.id, from: node, to: '(best other node)', cause: 'drain' })),
      empty: `${node} holds no jobs: maintenance only keeps new ones away.`,
      apply: () => api.post(`/cluster/nodes/${encodeURIComponent(node)}/drain`),
    };
  }

  async function applyPlan() {
    if (!plan) return;
    busy = true;
    const p = plan;
    try {
      const r = (await p.apply()) as Partial<ClusterMoves> | undefined;
      if (r?.moves) {
        seen = [...r.moves.map((m) => ({ at: Date.now(), job: m.job, from: m.from ?? null, to: m.to, cause: m.cause })), ...seen].slice(0, MAX_SEEN);
      }
      toasts.show('ok', `${p.title}: done.`);
      plan = null;
      moving = null;
    } catch (e) {
      toasts.show('bad', `${p.title}: ${refused(e)}`);
    } finally {
      busy = false;
    }
  }

  // ---- tables --------------------------------------------------------------------------------

  const sorted = $derived([...(jobs?.jobs ?? [])].sort((a, b) => (a.state === 'pending' ? -1 : 0) - (b.state === 'pending' ? -1 : 0) || a.id.localeCompare(b.id, 'en', { numeric: true })));
  const pending = $derived(sorted.filter((j) => j.state === 'pending'));
  const groupNodes = (job: ClusterJobView) => overview?.groups.find((g) => g.id === job.group)?.nodes ?? overview?.nodes.map((n) => n.id) ?? [];
  const age = (ms: number | null | undefined) => (ms ? `${duration(Math.max(0, (Date.now() - ms) / 1000))}` : '-');
  const canMove = $derived(auth.canOperate && !!jobs?.is_controller);
</script>

{#if !jobs}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the jobs.</p></div>
{:else if !jobs.enabled}
  <div class="pg"><EmptyState art="cluster" title="This server is not part of a cluster." text="Jobs are the placed streams and transcoders of a cluster." /></div>
{:else}
  <div class="pg">
    <div class="cl-strip" aria-label="Scheduler">
      <span><span class="k">Controller</span> <strong class="mono">{jobs.controller ?? 'none'}</strong>{#if jobs.is_controller} <span class="tag">this node</span>{/if}</span>
      <span><span class="k">Table</span> <span class="num">term {jobs.term}, generation {jobs.generation}</span></span>
      <span><span class="k">Rebalance</span> {jobs.rebalance === 'auto' ? 'automatic' : 'on request'}</span>
      <span><span class="k">Jobs</span> <span class="num">{jobs.jobs.length}</span>{#if pending.length > 0}, <strong class="cl-warn">{pending.length} pending</strong>{/if}</span>
      {#if auth.canOperate}
        <button type="button" class="btn small" disabled={busy || !jobs.is_controller} title={jobs.is_controller ? 'Plan a rebalance and look at it first' : 'Only the controller moves jobs'} onclick={() => void previewRebalance()}>Rebalance…</button>
      {/if}
    </div>
    {#if !jobs.is_controller && auth.canOperate}
      <p class="cl-note" role="note">Moves are made on the controller{jobs.controller ? ` (${jobs.controller})` : ''}. Open its dashboard to move jobs; this page shows the table this node has.</p>
    {/if}

    {#if plan}
      <section class="panel plan" aria-label="Preview of {plan.title}">
        <div class="panel-head">{plan.title}: preview</div>
        <div class="body">
          {#if plan.moves.length === 0}
            <p class="t-meta cl-none">{plan.empty}</p>
          {:else}
            <ul class="moves">
              {#each plan.moves as m (m.job + m.to)}
                <li><span class="mono">{m.job}</span>: {m.from ?? '(not placed)'} to <strong class="mono">{m.to}</strong> <span class="tag">{MOVE_CAUSE_TEXT[m.cause] ?? m.cause}</span></li>
              {/each}
            </ul>
            {#if plan.kind !== 'drain'}<p class="t-small cl-none">Non-exclusive jobs move make-before-break: the old node keeps the job until the new one is on air.</p>{/if}
          {/if}
          <div class="cl-strip">
            <button type="button" class="btn primary" disabled={busy || (plan.kind !== 'drain' && plan.moves.length === 0)} onclick={() => void applyPlan()}>{plan.kind === 'drain' ? 'Start maintenance' : 'Apply'}</button>
            <button type="button" class="btn" disabled={busy} onclick={() => (plan = null)}>Cancel</button>
          </div>
        </div>
      </section>
    {/if}

    <section class="cl-blk" aria-labelledby="cl-job-nodes">
      <header class="cl-bh"><div><h3 id="cl-job-nodes">Share per node</h3><p class="t-meta">The jobs of each node and how much of its scarcest resource they take.</p></div></header>
      <div class="cl-scroll">
        <table class="tbl stack" aria-label="Jobs per node">
          <thead><tr><th>Node</th><th>State</th><th class="r">Jobs</th><th>Share</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
          <tbody>
            {#each jobs.nodes as n (n.id)}
              <tr data-node={n.id}>
                <td class="first"><strong class="mono">{n.id}</strong></td>
                <td data-label="State">{n.draining ? 'In maintenance' : n.state}</td>
                <td class="r num" data-label="Jobs">{n.jobs}</td>
                <td data-label="Share">
                  {#if n.utilisation != null}<Meter fraction={Math.min(1, n.utilisation)} text="{Math.round(n.utilisation * 100)} %" label="Share of {n.id}" tone={toneOf(n.utilisation)} width={90} />{:else}<span class="t-small">capacity unknown</span>{/if}
                </td>
                <td class="r cl-acts">
                  {#if canMove && !n.draining}<button type="button" class="btn small" disabled={busy} onclick={() => previewDrain(n.id)}>Maintenance…</button>{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>

    <section class="cl-blk" aria-labelledby="cl-jobs">
      <header class="cl-bh"><div><h3 id="cl-jobs">Jobs</h3><p class="t-meta">Pending jobs come first, with the reason they wait.</p></div></header>
      {#if sorted.length === 0}
        <p class="t-meta cl-none">No placed streams or transcoders. Give a stream a placement to let the scheduler run it.</p>
      {:else}
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Jobs">
            <thead><tr><th>Job</th><th>Group</th><th>Node</th><th>State</th><th class="r">Since</th><th class="r"><span class="sr-only">Actions</span></th></tr></thead>
            <tbody>
              {#each sorted as j (j.id)}
                <tr data-job={j.id}>
                  <td class="first"><div class="cl-c"><strong class="mono">{j.id}</strong><span class="t-small">{JOB_KIND_TEXT[j.kind] ?? j.kind}{(j.exclusive ?? []).length > 0 ? ` · pinned (${(j.exclusive ?? []).join(', ')})` : ''}</span></div></td>
                  <td data-label="Group">{j.group ?? '-'}</td>
                  <td data-label="Node" class="mono">{j.node ?? '-'}</td>
                  <td data-label="State">
                    <div class="cl-c">
                      <span class:cl-warn={j.state !== 'assigned'} class:cl-bad={j.reported === 'fenced'}>{jobStateText(j)}</span>
                      {#if encodingText(j)}<span class="t-small">{encodingText(j)}</span>{/if}
                      {#if j.pending}<span class="t-small">{pendingText(j)}{j.pending.target ? ` (on its way to ${j.pending.target})` : ''}</span>{/if}
                    </div>
                  </td>
                  <td class="r num" data-label="Since">{age(j.since_ms)}</td>
                  <td class="r cl-acts">
                    {#if canMove && j.state !== 'pending'}
                      <button type="button" class="btn small" disabled={busy} onclick={() => (moving = moving?.job === j.id ? null : { job: j.id, to: '' })}>Move…</button>
                    {/if}
                  </td>
                </tr>
                {#if moving?.job === j.id}
                  <tr class="mv"><td colspan="6">
                    <div class="cl-strip">
                      <label class="t-small" for="mv-{j.id}">Move {j.id} to</label>
                      <select id="mv-{j.id}" class="cl-sel" bind:value={moving.to}>
                        <option value="">the best other node</option>
                        {#each groupNodes(j).filter((n) => n !== j.node) as n (n)}<option value={n}>{n}</option>{/each}
                      </select>
                      <button type="button" class="btn small" disabled={busy} onclick={() => void previewMove(j.id, moving?.to ?? '')}>Preview</button>
                    </div>
                  </td></tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="cl-blk" aria-labelledby="cl-moves">
      <header class="cl-bh"><div><h3 id="cl-moves">Recent moves</h3><p class="t-meta">Moves this page saw while it was open, and the ones made here.</p></div></header>
      {#if seen.length === 0}
        <p class="t-meta cl-none">No moves seen yet.</p>
      {:else}
        <ul class="moves" aria-label="Recent moves">
          {#each seen as m (m.at + m.job + m.to)}
            <li><span class="num t-small">{clockShort(m.at)}</span> <span class="mono">{m.job}</span>: {m.from ?? '(not placed)'} to <strong class="mono">{m.to}</strong> <span class="tag">{MOVE_CAUSE_TEXT[m.cause] ?? 'Moved'}</span></li>
          {/each}
        </ul>
      {/if}
    </section>
  </div>
{/if}

<style>
  .plan .body {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    padding: var(--s-4);
  }
  .moves {
    margin: 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    font-size: var(--t-body);
  }
  .mv td {
    background: var(--frame-bg);
  }
</style>
