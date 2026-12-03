<script lang="ts">
  // Cluster, Archives: per stream with an archive anywhere in the cluster, what every node holds and
  // how the copies stand (recording, mirror with its lag, repair with its holes). From the range
  // tables this node already has: nothing here asks another node.
  import { lagTone, lagWord, NODE_STATE_TEXT } from '../lib/cluster';
  import { bytes, duration } from '../lib/format';
  import { live } from '../lib/live.svelte';
  import '../lib/stack-table.css';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import './cluster/cluster.css';

  const dvr = $derived(live.cluster?.dvr ?? null);
  const MODE: Record<string, string> = { record: 'Records', mirror: 'Copies', repair: 'Repairs' };
  const SYNC: Record<string, string> = { syncing: 'Syncing', idle: 'In step', waiting: 'Waiting', error: 'Error', repairing: 'Repairing' };
</script>

{#if !dvr}
  <div class="pg"><p class="cl-wait" aria-busy="true">Loading the archives.</p></div>
{:else if !dvr.enabled}
  <div class="pg"><EmptyState art="cluster" title="This server is not part of a cluster." text="Archive replication is shown for the nodes of a cluster." /></div>
{:else if dvr.streams.length === 0}
  <div class="pg"><EmptyState art="archive" title="No archives in the cluster." text="Streams that record (DVR) on any node show up here with the state of every copy." /></div>
{:else}
  <div class="pg">
    {#each dvr.streams as s (s.stream)}
      <section class="cl-blk" aria-labelledby="dvr-{s.stream}" data-dvr-stream={s.stream}>
        <header class="cl-bh">
          <div>
            <h3 id="dvr-{s.stream}">{s.stream}</h3>
            <p class="t-meta">{s.nodes.length} node{s.nodes.length === 1 ? '' : 's'} keep an archive. <a href="#/streams/{encodeURIComponent(s.stream)}">Open the stream</a></p>
          </div>
        </header>
        <div class="cl-scroll">
          <table class="tbl stack" aria-label="Archives of {s.stream}">
            <thead><tr><th>Node</th><th>Role</th><th>Copies from</th><th class="r">Lag</th><th class="r">Behind</th><th class="r">Holes</th><th class="r">Held</th></tr></thead>
            <tbody>
              {#each s.nodes as n (n.node)}
                <tr data-node={n.node}>
                  <td class="first"><strong class="mono">{n.node}</strong>{#if n.is_self} <span class="tag">this node</span>{/if}{#if n.state !== 'up'} <span class="tag">{NODE_STATE_TEXT[n.state]}, last table</span>{/if}</td>
                  <td data-label="Role">{MODE[n.mode] ?? n.mode}{#if n.sync_state}<span class="t-small"> · {SYNC[n.sync_state] ?? n.sync_state}</span>{/if}</td>
                  <td data-label="Copies from" class="mono">{n.provider ?? '-'}</td>
                  <td class="r num" data-label="Lag" class:cl-bad={lagTone(n.lag_s) === 'bad'} class:cl-warn={lagTone(n.lag_s) === 'warn'}>{n.mode === 'mirror' ? lagWord(n.lag_s) : '-'}</td>
                  <td class="r num" data-label="Behind">{n.mode === 'mirror' && n.bytes_behind != null ? bytes(n.bytes_behind) : '-'}</td>
                  <td class="r num" data-label="Holes" class:cl-warn={(n.holes ?? 0) > 0}>{n.holes != null ? n.holes : '-'}</td>
                  <td class="r num" data-label="Held">{duration(n.seconds)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/each}
  </div>
{/if}
