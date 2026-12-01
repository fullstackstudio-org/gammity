<script lang="ts">
  // The hot-standby pair (AD-56, task 15.12): the role of both nodes, how the peer stands, the
  // witnesses, whether this node was promoted by force, and the switch action. A switch hands the
  // active role over (the active node steps down first, then the other is promoted); `force` is
  // only on offer while the peer does not answer, with the warning that goes with it.
  import { api, ApiFailure, errorText } from '../lib/api';
  import type { StandbyView } from '../lib/api-types';
  import { auth } from '../lib/auth.svelte';
  import { switchPlan, witnessText } from '../lib/cluster';
  import { duration } from '../lib/format';
  import { toasts } from '../lib/toast.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import './cluster/cluster.css';

  let { standby: sb }: { standby: StandbyView } = $props();

  const plan = $derived(switchPlan(sb));
  const ROLE: Record<string, string> = { active: 'Active', passive: 'Passive', init: 'Deciding' };
  let busy = $state(false);

  async function run(force: boolean) {
    busy = true;
    try {
      await api.post('/cluster/standby/switch', force ? { force: true } : {});
      toasts.show('ok', force ? `Node ${sb.node} promoted by force.` : `Active role handed to ${plan.to}.`);
    } catch (e) {
      toasts.show('bad', `Switch refused: ${e instanceof ApiFailure ? e.message : errorText(e)}`);
    } finally {
      busy = false;
    }
  }
</script>

<section class="cl-blk" aria-labelledby="cl-standby">
  <header class="cl-bh">
    <div>
      <h3 id="cl-standby">Standby pair</h3>
      <p class="t-meta">Two nodes run every stream warm; outputs that must not exist twice send from the active node only.</p>
    </div>
  </header>
  <div class="panel pair">
    <div class="side" data-standby-node={sb.node}>
      <span class="t-label">This node</span>
      <strong class="mono">{sb.node}</strong>
      <span class="role" class:on={sb.role === 'active'}>{ROLE[sb.role] ?? sb.role}</span>
      <span class="t-small">Priority {sb.priority}{sb.preempt ? ', takes the role back when it returns' : ''}</span>
      <span class="t-small">{sb.reason ?? 'Deciding'}; {sb.transitions} change{sb.transitions === 1 ? '' : 's'} since start</span>
      {#if sb.yielded}<span class="t-small">Handed over by hand: it does not take the role back by rank.</span>{/if}
      {#if sb.forced}<span class="t-small cl-bad">Promoted by force while the peer did not answer. The witnesses do not demote it until the peer is heard again.</span>{/if}
    </div>
    <div class="side" data-standby-node={sb.peer.id}>
      <span class="t-label">Peer</span>
      <strong class="mono">{sb.peer.id}</strong>
      <span class="role" class:on={sb.peer.role === 'active'} class:off={!sb.peer.up}>{sb.peer.up ? (ROLE[sb.peer.role ?? ''] ?? 'Unknown') : 'Not answering'}</span>
      <span class="t-small">{sb.peer.up ? `Heard ${sb.peer.heard_ms_ago != null ? duration(sb.peer.heard_ms_ago / 1000) : 'now'} ago` : `No heartbeat for ${sb.dead_after_ms / 1000} s or more`}{sb.peer.priority != null ? `, priority ${sb.peer.priority}` : ''}</span>
      {#if sb.peer.error}<span class="t-small cl-bad">{sb.peer.error}</span>{/if}
    </div>
    <div class="side">
      <span class="t-label">Witnesses</span>
      <strong>{witnessText(sb)}</strong>
      <span class="t-small">Pair status: {sb.witness === 'unconfigured' ? 'no witnesses' : sb.witness}</span>
      {#each sb.witnesses as w (w.target)}
        <span class="t-small mono" class:cl-bad={w.reachable === false}>{w.target}: {w.reachable == null ? 'not probed' : w.reachable ? 'reachable' : 'unreachable'}</span>
      {/each}
    </div>
  </div>

  {#if auth.canOperate}
    <div class="cl-strip">
      {#if plan.refused === null}
        <ConfirmButton
          label={sb.role === 'active' ? `Hand over to ${plan.to}` : `Make ${plan.to} active`}
          confirmText={sb.role === 'active' ? `Hand the active role to ${plan.to}?` : `Make ${plan.to} active?`}
          {busy}
          onconfirm={() => void run(false)}
        />
        <span class="t-small">The active node steps down first, then the other is promoted.</span>
      {:else}
        <p class="cl-note" role="note">{plan.refused}</p>
      {/if}
      {#if plan.forceOffered}
        <ConfirmButton
          label="Promote anyway (force)"
          confirmText="Force {sb.node} to active? Two active nodes would both send."
          danger
          {busy}
          onconfirm={() => void run(true)}
        />
      {/if}
    </div>
  {/if}
</section>

<style>
  .pair {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .side {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
  }
  .role {
    font-weight: 600;
  }
  .role.on {
    color: var(--onair);
  }
  .role.off {
    color: var(--alarm);
  }
</style>
