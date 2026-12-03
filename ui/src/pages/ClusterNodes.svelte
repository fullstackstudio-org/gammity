<script lang="ts">
  // Cluster, Nodes: every node as this server sees it (state, roles, groups, version, load per
  // resource, GPUs, clock skew, config sync) with the controller and its term, and drain / undrain
  // for operators. When `cluster.standby` is set the hot-standby pair panel sits above the table.
  // State arrives over the `cluster` topic (latest wins); nothing here asks another node.
  import { api, errorText } from '../lib/api';
  import type { ClusterNodeView } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { gpuLines, loadBars, NODE_STATE_TEXT, nodeLamp, nodeUiBase, skewWord, syncWord } from '../lib/cluster';
  import { duration } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import '../lib/stack-table.css';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import JoinCodes from '../lib/components/JoinCodes.svelte';
  import Lamp from '../lib/components/Lamp.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import AddNodeDialog from './cluster/AddNodeDialog.svelte';
  import ConnectDialog from './link/ConnectDialog.svelte';
  import ClusterStandby from './ClusterStandby.svelte';
  import './cluster/cluster.css';

  const view = $derived(live.cluster?.overview ?? null);
  const nodes = $derived(view?.nodes ?? []);
  const controller = $derived(view?.controller ?? null);
  const configNodes = $derived((live.configRaw as { cluster?: { nodes?: { id: string; api_url?: string | null }[] } } | null)?.cluster?.nodes);
  let busy = $state<string | null>(null);
  let adding = $state(false);
  let connecting = $state(false);
  /** Bumped when a join code was made, so the list of codes loads again. */
  let codesSeq = $state(0);

  const isDraining = (n: ClusterNodeView) => n.state === 'draining' || n.status?.draining === true;

  async function drain(n: ClusterNodeView, on: boolean) {
    busy = n.id;
    try {
      await api.post(`/cluster/nodes/${encodeURIComponent(n.id)}/${on ? 'drain' : 'undrain'}`);
      toasts.show('ok', on ? `Node ${n.id} drains: its jobs move away one by one.` : `Node ${n.id} takes jobs again.`);
    } catch (e) {
      toasts.show('bad', `Node ${n.id}: ${errorText(e)}`);
    } finally {
      busy = null;
    }
  }

  const warnings = $derived(
    nodes.flatMap((n) => [
      ...(n.clock_warning ? [`${n.id}: clock differs by ${skewWord(n.clock_skew_ms)}; signed requests may be refused.`] : []),
      ...(n.status?.shared?.out_of_sync ? [`${n.id}: refused the newest shared configuration and runs its last good one.`] : []),
      ...(n.error && n.state !== 'up' ? [`${n.id}: ${n.error}`] : []),
    ]),
  );
</script>

{#if !view}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the cluster.</p></div>
{:else if !view.enabled}
  <div class="pg">
    <EmptyState title="This server is not part of a cluster." text="To run several gammity servers as one, join this server to a cluster with a code from one of its nodes, or add a cluster section in the settings.">
      {#if auth.canAdmin}<button type="button" class="btn primary" onclick={() => (connecting = true)}>Connect with a code</button>{/if}
    </EmptyState>
    <ConnectDialog bind:open={connecting} />
  </div>
{:else}
  <div class="pg">
    <div class="cl-strip" aria-label="Cluster summary">
      <span><span class="k">This node</span> <strong class="mono">{view.node}</strong></span>
      <span>
        <span class="k">Controller</span>
        {#if controller?.id}<strong class="mono">{controller.id}</strong> <span class="tag">term {controller.term}</span>{:else}<strong>none</strong>{/if}
      </span>
      {#each view.states as s (s.state)}
        <span class="inline-flex items-center gap-1.5"><Lamp state={nodeLamp(s.state)} /> <span class="num">{s.count}</span> {NODE_STATE_TEXT[s.state].toLowerCase()}</span>
      {/each}
    </div>

    {#if warnings.length > 0}
      <ul class="cl-note" aria-label="Warnings">
        {#each warnings as w (w)}<li>{w}</li>{/each}
      </ul>
    {/if}

    {#if view.standby}<ClusterStandby standby={view.standby} />{/if}

    <section class="cl-blk" aria-labelledby="cl-nodes">
      <header class="cl-bh">
        <div>
          <h3 id="cl-nodes">Nodes</h3>
          <p class="t-meta">As this server sees them, from the status each node reports once a second.</p>
        </div>
        {#if auth.canAdmin}<button type="button" class="btn" onclick={() => (adding = true)}><Icon name="plus" size={15} /> Add node</button>{/if}
      </header>
      <div class="cl-scroll">
        <table class="tbl stack" aria-label="Cluster nodes">
          <thead>
            <tr><th>Node</th><th>Roles and groups</th><th>Load</th><th>GPUs</th><th>Clock</th><th>Config</th><th class="r"><span class="sr-only">Actions</span></th></tr>
          </thead>
          <tbody>
            {#each nodes as n (n.id)}
              {@const bars = loadBars(n)}
              {@const gpus = gpuLines(n.status?.capacity?.gpus)}
              {@const sync = syncWord(n.status?.shared)}
              {@const base = nodeUiBase(n.id, view.node, configNodes)}
              <tr data-node={n.id}>
                <td class="first">
                  <div class="cl-c">
                    <span class="inline-flex items-center gap-1.5">
                      <Lamp state={nodeLamp(n.state)} />
                      <strong class="mono">{n.id}</strong>
                      {#if n.self}<span class="tag">this node</span>{/if}
                      {#if controller?.id === n.id}<span class="tag kind" title="The controller of the cluster">Controller · term {controller.term}</span>{/if}
                    </span>
                    <span class="t-small" class:cl-bad={n.state === 'down' || n.state === 'unauthorized' || n.state === 'incompatible'}>
                      {isDraining(n) && n.state !== 'draining' ? 'Up, draining' : NODE_STATE_TEXT[n.state]}{#if n.last_seen_ms_ago != null && !n.self && n.state !== 'up'}, last seen {duration(n.last_seen_ms_ago / 1000)} ago{/if}
                    </span>
                    <span class="t-small">{n.status?.version ? `gammity ${n.status.version}` : 'version unknown'}{n.zone ? ` · ${n.zone}` : ''}</span>
                  </div>
                </td>
                <td data-label="Roles and groups">
                  <div class="cl-c">
                    <div class="cl-tags">{#each n.roles as r (r)}<span class="tag">{r}</span>{/each}</div>
                    <span class="t-small">{n.groups.length > 0 ? `Groups: ${n.groups.join(', ')}` : 'No group'}</span>
                  </div>
                </td>
                <td data-label="Load">
                  {#if bars.length === 0}
                    <span class="t-small">No status yet</span>
                  {:else}
                    <div class="cl-c bars">
                      {#each bars as b (b.key)}
                        <div class="bar"><span class="t-small bl">{b.label}</span><Meter fraction={b.fraction} text={b.text} label="{b.label} of {n.id}" tone={b.tone} width={70} /></div>
                      {/each}
                    </div>
                  {/if}
                </td>
                <td data-label="GPUs">
                  {#if gpus.length === 0}<span class="t-small">None</span>{:else}
                    <div class="cl-c">
                      {#each gpus as g (g.id)}
                        <span class="t-small" class:cl-warn={g.degraded}>
                          {g.name}: {g.sessions} sessions{#if g.memory}, {g.memory}{/if}{#if g.degraded} (degraded){/if}
                        </span>
                      {/each}
                    </div>
                  {/if}
                </td>
                <td data-label="Clock" class="num" class:cl-bad={n.clock_warning}>{n.self ? '-' : skewWord(n.clock_skew_ms)}</td>
                <td data-label="Config"><span class:cl-bad={sync.bad}>{sync.text}</span></td>
                <td class="r cl-acts">
                  {#if base !== null && !n.self}<a class="btn small" href="{base}/#/cluster/nodes" target="_blank" rel="noopener">Open</a>{/if}
                  {#if auth.canOperate}
                    {#if isDraining(n)}
                      <button type="button" class="btn small" disabled={busy === n.id} onclick={() => void drain(n, false)}>Undrain</button>
                    {:else}
                      <ConfirmButton small label="Drain" confirmText="Drain {n.id}?" busy={busy === n.id} title="Move the jobs of this node away, one by one" onconfirm={() => void drain(n, true)} />
                    {/if}
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if !auth.canOperate}<p class="t-meta cl-none">Your role can look at the cluster but not drain nodes.</p>{/if}
    </section>

    <JoinCodes kind="cluster" refresh={codesSeq} heading="Join codes for new nodes" />
    <AddNodeDialog bind:open={adding} taken={nodes.map((n) => n.id)} oncreated={() => (codesSeq += 1)} />
  </div>
{/if}

<style>
  .bars {
    gap: 3px;
  }
  .bar {
    display: grid;
    grid-template-columns: 92px auto;
    align-items: center;
    gap: var(--s-2);
  }
  .bl {
    white-space: nowrap;
  }
</style>
