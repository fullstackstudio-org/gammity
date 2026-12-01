<script lang="ts">
  // Cluster, Secret rotation: changes the shared cluster secret on every node, in three steps that
  // the cluster runs by itself (accept both, sign with the new one, retire the old one). The
  // panel shows where it is, which node has confirmed which step and what can be done about a node
  // that does not answer. It reads `GET /cluster/secret/rotation` every 2 s while a rotation runs.
  import { onMount } from 'svelte';
  import { api, errorText } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { dateTime } from '../../lib/format';
  import { LOCAL_TEXT, NODE_STEP_TEXT, PHASE_TEXT, rotationActive, stepStates, type RotationView } from '../../lib/pairing';
  import { toasts } from '../../lib/toast.svelte';
  import '../../lib/stack-table.css';
  import Modal from '../../lib/components/Modal.svelte';
  import './cluster.css';

  let view = $state.raw<RotationView | null>(null);
  let busy = $state(false);
  let ask = $state<'start' | 'force' | 'abort' | null>(null);
  let askOpen = $state(false);
  let error = $state<string | null>(null);
  const uid = $props.id();

  const rotation = $derived(view?.rotation ?? null);
  const active = $derived(rotationActive(view));
  const steps = $derived(stepStates(rotation?.phase ?? null));
  const nodes = $derived(Object.entries(rotation?.nodes ?? {}).sort(([a], [b]) => a.localeCompare(b)));

  async function load() {
    try {
      view = await api.get<RotationView>('/cluster/secret/rotation');
    } catch {
      // Not a cluster member (409 no_cluster) or no access: the panel stays out of the way.
      // A failed poll in the middle of a rotation keeps what was shown.
      if (!active) view = null;
    }
  }

  onMount(() => {
    void load();
  });

  // Polls every 2 s while a rotation is running.
  $effect(() => {
    if (!active) return;
    const timer = window.setInterval(() => void load(), 2000);
    return () => window.clearInterval(timer);
  });

  function open(what: 'start' | 'force' | 'abort') {
    error = null;
    ask = what;
    askOpen = true;
  }

  async function run() {
    const what = ask;
    if (!what || busy) return;
    busy = true;
    error = null;
    try {
      if (what === 'start') view = await api.post<RotationView>('/cluster/secret/rotate');
      else if (what === 'force') view = await api.post<RotationView>('/cluster/secret/rotation/force');
      else view = await api.delete<RotationView>('/cluster/secret/rotation');
      askOpen = false;
      toasts.show('ok', what === 'start' ? 'Rotation started.' : what === 'force' ? 'Unconfirmed nodes are skipped.' : 'Rotation is being stopped.');
      await load();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }

  const badge = (s: string) => (s === 'done' ? 'onair' : s === 'failed' ? 'error' : s === 'skipped' ? 'off' : 'starting');
</script>

{#if auth.canAdmin && view}
  <section class="cl-blk rot" aria-labelledby="{uid}-h" data-phase={rotation?.phase ?? 'none'}>
    <header class="cl-bh">
      <div>
        <h3 id="{uid}-h">Secret rotation</h3>
        <p class="t-meta">Changes the secret that every node of the cluster signs its requests with, on all nodes, without a restart. {LOCAL_TEXT[view.local]}</p>
      </div>
      <div class="acts">
        {#if view.can_force}<button type="button" class="btn" onclick={() => open('force')}>Skip unconfirmed nodes</button>{/if}
        {#if view.can_abort}<button type="button" class="btn danger" onclick={() => open('abort')}>Abort rotation</button>{/if}
        {#if !active}<button type="button" class="btn primary" disabled={!view.can_start} onclick={() => open('start')}>Start rotation</button>{/if}
      </div>
    </header>

    {#if !active && view.blocked}<p class="cl-note" role="note">{view.blocked}</p>{/if}

    {#if rotation}
      <p class="phase" role="status"><strong>{PHASE_TEXT[rotation.phase]}</strong>
        <span class="t-small">Started {dateTime(rotation.started_ms)}{#if rotation.started_by} by {rotation.started_by}{/if}{#if rotation.finished_ms}, finished {dateTime(rotation.finished_ms)}{/if}</span>
      </p>
      <ol class="steps" aria-label="Rotation steps">
        {#each steps as s, i (s.key)}
          <li data-step={s.key} data-state={s.state} aria-current={s.state === 'current' ? 'step' : undefined}>
            <span class="n" aria-hidden="true">{s.state === 'done' ? '✓' : i + 1}</span>
            <span class="txt"><strong>{s.label}</strong><span class="t-small">{s.text}</span></span>
          </li>
        {/each}
      </ol>
      <div class="cl-scroll">
        <table class="tbl stack" aria-label="Rotation per node">
          <thead><tr><th>Node</th><th>Step confirmed</th><th class="r">Tries</th><th>Last answer</th></tr></thead>
          <tbody>
            {#each nodes as [id, n] (id)}
              <tr data-node={id} data-state={n.state}>
                <td class="first"><strong class="mono">{id}</strong></td>
                <td data-label="Step confirmed"><span class="st" data-tone={badge(n.state)}>{NODE_STEP_TEXT[n.state]}</span></td>
                <td data-label="Tries" class="r num">{n.attempts}</td>
                <td data-label="Last answer" class:cl-bad={!!n.error}>{n.error ?? (n.at_ms ? dateTime(n.at_ms) : '–')}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if rotation.skipped.length > 0}
        <p class="cl-note" role="note">Skipped: {rotation.skipped.join(', ')}. These nodes keep the old secret and stop talking to the cluster once the old secret is retired; pair them again with a join code.</p>
      {/if}
    {:else}
      <p class="t-meta cl-none">No rotation has run. Start one to replace the cluster secret on every node.</p>
    {/if}
  </section>
{/if}

<Modal title={ask === 'start' ? 'Rotate the cluster secret?' : ask === 'force' ? 'Skip the nodes that have not confirmed?' : 'Abort the rotation?'} bind:open={askOpen}>
  {#if ask === 'start'}
    <p>This server makes a new secret and the cluster applies it on every node by itself, in three steps: accept both secrets, sign with the new one, retire the old one. Nothing needs a restart, and no secret is shown or typed.</p>
    <p class="t-meta">A node that is down when it runs catches up when it is back, as long as it is back before the retire step. Keep this page open to follow it.</p>
  {:else if ask === 'force'}
    <p>The rotation goes on without the nodes that have not confirmed this step.</p>
    <p class="warn"><strong>A skipped node keeps the old secret.</strong> When the old secret is retired it can no longer talk to the cluster, until it is paired again with a join code.</p>
  {:else}
    <p>Every node goes back to the old secret. The new secret is dropped. This only works while the rotation is still accepting both secrets.</p>
  {/if}
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (askOpen = false)}>Cancel</button>
    <button type="button" class="btn primary" class:danger={ask !== 'start'} disabled={busy} onclick={() => void run()}>
      {ask === 'start' ? 'Start rotation' : ask === 'force' ? 'Skip those nodes' : 'Abort rotation'}
    </button>
  {/snippet}
</Modal>

<style>
  .acts {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
  }
  .phase {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--s-2) var(--s-3);
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
    gap: var(--s-2);
  }
  .steps li {
    display: flex;
    gap: var(--s-2);
    align-items: flex-start;
    padding: var(--s-2) var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
    color: var(--ink-3);
  }
  .steps li[data-state='current'] {
    border-color: var(--navy);
    color: var(--ink);
  }
  .steps li[data-state='done'] {
    color: var(--ink-2);
  }
  .n {
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    flex-shrink: 0;
    border: 1px solid var(--line-strong);
    border-radius: 50%;
    font-size: var(--t-meta);
  }
  li[data-state='current'] .n {
    background: var(--navy);
    border-color: var(--navy);
    color: var(--paper);
  }
  li[data-state='done'] .n {
    border-color: var(--onair);
    color: var(--onair);
  }
  .txt {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .st[data-tone='onair'] {
    color: var(--onair);
  }
  .st[data-tone='error'] {
    color: var(--alarm);
  }
  .warn {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border-left: 3px solid var(--alarm);
    background: var(--warn-tint);
  }
  .err {
    margin: 0;
    color: var(--alarm);
    font-weight: 500;
  }
  p {
    margin: 0;
  }
</style>
