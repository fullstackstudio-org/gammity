<script lang="ts">
  // Cluster, Balancer: how the balancer of this node weighs the delivery nodes now (weight, share of
  // the viewers, status), how many redirects went where and why, and the last decisions. Only a
  // node with the `balancer` role answers `/lb/`; on the others the page says so.
  import { NODE_STATE_TEXT } from '../lib/cluster';
  import { clockShort, int } from '../lib/format';
  import { BALANCER_REASON as REASON } from '../lib/hookview';
  import { live } from '../lib/live.svelte';
  import { settingsHref } from '../lib/nav';
  import '../lib/stack-table.css';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Meter from '../lib/components/Meter.svelte';
  import './cluster/cluster.css';

  const lb = $derived(live.cluster?.balancer ?? null);
  const STATUS: Record<string, string> = {
    available: 'Available',
    overloaded: 'Full (last choice)',
    draining: 'Draining (last resort)',
    not_deliver: 'Does not deliver',
    unavailable: 'Not available',
    no_stream: 'Does not have the stream',
    no_play_url: 'No play URL',
  };
  const maxWeight = $derived(Math.max(1, ...(lb?.nodes ?? []).map((n) => n.weight)));
</script>

{#if !lb}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the balancer.</p></div>
{:else}
  <div class="pg">
    {#if !lb.enabled}
      <p class="cl-note" role="note">This node has no <span class="mono">balancer</span> role, so it does not answer <span class="mono">/lb/</span>. The weights below are what it would use.</p>
    {/if}
    <section class="cl-blk" aria-labelledby="lb-nodes">
      <header class="cl-bh"><div><h3 id="lb-nodes">Delivery nodes</h3><p class="t-meta">A node above {Math.round(lb.max_load * 100)} % of its scarcest resource counts as full and is chosen only when no other node has room.</p></div></header>
      {#if lb.nodes.length === 0}
        <p class="t-meta cl-none">No nodes.</p>
      {:else}
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Balancer nodes">
            <thead><tr><th>Node</th><th>Status</th><th>Load</th><th>Weight</th><th class="r">Share of viewers</th></tr></thead>
            <tbody>
              {#each lb.nodes as n (n.id)}
                <tr data-node={n.id}>
                  <td class="first"><strong class="mono">{n.id}</strong>{#if n.is_self} <span class="tag">this node</span>{/if}{#if n.zone} <span class="tag zone" title="Zone (location)">{n.zone}</span>{/if}</td>
                  <td data-label="Status"><span class:cl-bad={n.status === 'unavailable'} class:cl-warn={n.status === 'overloaded' || n.status === 'draining'}>{STATUS[n.status] ?? n.status}</span><span class="t-small"> · {NODE_STATE_TEXT[n.state]}</span>{#if (n.unaligned_streams ?? 0) > 0} <span class="tag cl-warn" title="Aligned streams of this node that are behind or ahead of their group. Viewers of those streams go to aligned nodes first.">{n.unaligned_streams} not aligned</span>{/if}</td>
                  <td data-label="Load"><Meter fraction={Math.min(1, n.load)} text="{Math.round(n.load * 100)} %" label="Load of {n.id}" tone={n.load >= lb.max_load ? 'bad' : n.load >= lb.max_load - 0.15 ? 'warn' : 'ok'} width={90} /></td>
                  <td data-label="Weight"><Meter fraction={n.weight / maxWeight} text={n.weight.toFixed(2)} label="Weight of {n.id}" width={90} /></td>
                  <td class="r num" data-label="Share">{n.share > 0 ? `${Math.round(n.share * 100)} %` : '-'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    <section class="cl-blk" aria-labelledby="lb-counters">
      <header class="cl-bh"><div><h3 id="lb-counters">Redirects</h3><p class="t-meta">Counted since this node started.</p></div></header>
      {#if lb.counters.length === 0}
        <p class="t-meta cl-none">No redirects yet.</p>
      {:else}
        <ul class="cl-tags" aria-label="Redirect counters">
          {#each lb.counters as c (c.node + c.reason)}
            <li class="tag"><span class="mono">{c.node}</span> · {REASON[c.reason] ?? c.reason} · <span class="num">{int(c.count)}</span></li>
          {/each}
        </ul>
      {/if}
    </section>

    {#if lb.redirect}
      {@const r = lb.redirect}
      <section class="cl-blk" aria-labelledby="lb-hook" data-balancer-hook>
        <header class="cl-bh">
          <div>
            <h3 id="lb-hook">Hook that says where to send viewers</h3>
            <p class="t-meta">
              {#if r.endpoint}Asks hook <span class="mono">{r.endpoint}</span> before a viewer is sent to a node.{:else}No hook is set any more; these counts are from the time one was.{/if}
              A viewer is never refused because of it: when the hook fails, is slow or has no opinion, the balancer chooses as above. Set in <a href="#/nodes/settings">Nodes, Settings</a>.
            </p>
          </div>
        </header>
        {#if r.hook + r.cached + r.default === 0}
          <p class="t-meta cl-none">No viewer was sent yet.</p>
        {:else}
          <ul class="cl-tags" aria-label="Hook counters">
            <li class="tag">Chosen by the hook · <span class="num">{int(r.hook)}</span></li>
            <li class="tag">From an earlier answer · <span class="num">{int(r.cached)}</span></li>
            <li class="tag">Chosen by the balancer · <span class="num">{int(r.default)}</span></li>
          </ul>
        {/if}
      </section>
    {/if}

    <section class="cl-blk" aria-labelledby="lb-decisions">
      <header class="cl-bh"><div><h3 id="lb-decisions">Last decisions</h3><p class="t-meta">Newest first. Client addresses and paths are not kept.</p></div></header>
      {#if lb.decisions.length === 0}
        <p class="t-meta cl-none">No decisions yet.</p>
      {:else}
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Balancer decisions">
            <thead><tr><th>When</th><th>Stream</th><th>Kind</th><th>Viewer zone</th><th>Chosen</th><th>Why</th></tr></thead>
            <tbody>
              {#each lb.decisions as d (d.at_ms + (d.stream ?? '') + (d.node ?? ''))}
                <tr>
                  <td class="first num">{clockShort(d.at_ms)}</td>
                  <td data-label="Stream" class="mono">{d.stream ?? '-'}</td>
                  <td data-label="Kind">{d.family}</td>
                  <td data-label="Zone">{d.client_zone ?? '-'}</td>
                  <td data-label="Chosen" class="mono" class:cl-bad={!d.node}>{d.node ?? 'none'}</td>
                  <td data-label="Why">{REASON[d.reason] ?? d.reason}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  </div>
{/if}
