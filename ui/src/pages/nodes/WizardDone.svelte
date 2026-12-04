<script lang="ts" module>
  import type { CreatedCode } from '../../lib/pairing';
  import type { Relation } from '../../lib/nodewizard';

  /** The outcome of the last step. */
  export type Outcome =
    | { kind: 'code'; relation: 'downstream' | 'neighbor'; id: string; created: CreatedCode }
    | { kind: 'upstream'; id: string; publisher: string; peerId: string; pinned: boolean }
    | { kind: 'cluster'; id: string; nodes: number | null; started: boolean }
    | { kind: 'saved'; relation: Relation; id: string; review: boolean };
</script>

<script lang="ts">
  // What Add node shows once its last step is done: the join code to copy, with "Waiting for the
  // other server" that turns into the new row when it connects (Downstream, Neighbor); the
  // answer of a join or a started cluster; or what was saved.
  import type { NodesOverview } from '../../lib/api-types';
  import { appeared } from '../../lib/nodewizard';
  import { rowState } from '../../lib/nodes';
  import PairingCode from '../../lib/components/PairingCode.svelte';
  import StatusMark from '../../lib/components/StatusMark.svelte';
  import { art } from '../../lib/illustrations/art';
  import '../../lib/drawer.css';

  let { outcome, overview, onchangeaddress }: { outcome: Outcome; overview: NodesOverview | null; onchangeaddress?: () => void } = $props();

  const row = $derived(outcome.kind === 'code' ? appeared(overview, outcome.relation, outcome.id) : undefined);
  const state = $derived(row ? rowState(row) : null);
</script>

<div class="done">
  {#if outcome.kind === 'code'}
    <PairingCode
      created={outcome.created}
      where={outcome.relation === 'downstream' ? 'On the other server choose Add node, Upstream, and paste this code there.' : 'On the new node choose Add node, Neighbor, join its cluster, and paste this code there.'}
      onchangeaddress={onchangeaddress}
    />
    <div class="wait" role="status" aria-live="polite" data-waiting={row ? 'connected' : 'waiting'}>
      {#if row && state}
        <StatusMark status={state.mark} label={`${outcome.id}: ${state.word}`} />
        <span class="ld-hint">The other server used the code. It is in the list now.</span>
      {:else}
        <StatusMark status="starting" label="Waiting for the other server" />
        <span class="ld-hint">This turns into the new node as soon as it has used the code.</span>
      {/if}
    </div>
  {:else if outcome.kind === 'upstream'}
    <img class="ok" src={art.success} alt="" width="88" height="88" />
    <p><strong>Connected.</strong> This server reads from <span class="mono">{outcome.publisher}</span> as the upstream <span class="mono">{outcome.id}</span>, known there as <span class="mono">{outcome.peerId}</span>.</p>
    <p class="ld-hint">{outcome.pinned ? 'The certificate of that server is pinned, so only that server is trusted.' : 'The connection is not pinned to a certificate (insecure pairing).'}</p>
  {:else if outcome.kind === 'cluster'}
    <img class="ok" src={art.success} alt="" width="88" height="88" />
    <p>
      <strong>{outcome.started ? 'A cluster is set up here' : 'This server joined the cluster'} as <span class="mono">{outcome.id}</span>{#if outcome.nodes !== null} ({outcome.nodes} {outcome.nodes === 1 ? 'node' : 'nodes'}){/if}.</strong>
    </p>
    <p>The cluster section is saved in the config. <strong>Restart gammity</strong> on this server to start as a cluster node.</p>
    {#if outcome.started}<p class="ld-hint">Then add the other nodes with Add node, Neighbor.</p>{/if}
  {:else}
    <img class="ok" src={art.success} alt="" width="88" height="88" />
    <p>{outcome.review ? 'Nothing is saved yet: the change is in the review.' : `Saved. ${outcome.id} is in the list.`}</p>
  {/if}
</div>

<style>
  .done {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .done p {
    margin: 0;
  }
  .ok {
    mix-blend-mode: multiply;
  }
  .wait {
    display: flex;
    flex-direction: column;
    gap: var(--s-1);
    padding-top: var(--s-3);
    border-top: 1px solid var(--line);
  }
</style>
