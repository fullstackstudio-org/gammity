<script lang="ts">
  // Join a cluster with a code (`POST /cluster/join`): for a server that is not a cluster member.
  // The code comes from "Add node" on the cluster's controller. This server writes the cluster
  // section into its config itself; gammity must be restarted afterwards to start as a node.
  import { api, errorText } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { live } from '../../lib/live.svelte';
  import { hasListenerFor, listenersOf, prefillUrl } from '../../lib/pairing';
  import InsecurePairing from '../../lib/components/InsecurePairing.svelte';
  import '../link/drawer.css';

  interface Joined {
    node_id: string;
    nodes: unknown;
    restart_required: boolean;
  }

  const uid = $props.id();
  const listeners = $derived(listenersOf(live.configRaw));
  const hasListener = $derived(hasListenerFor(listeners, 'cluster'));
  const suggested = $derived(prefillUrl(window.location, listeners, 'cluster'));

  let code = $state('');
  let url = $state('');
  let touched = $state(false);
  let playUrl = $state('');
  let apiUrl = $state('');
  let insecure = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let joined = $state.raw<Joined | null>(null);

  // The address starts from the dashboard's own address and the port of the cluster listener, until typed over.
  $effect(() => {
    if (!touched) url = suggested;
  });

  const nodeCount = $derived.by(() => {
    const n = joined?.nodes;
    return Array.isArray(n) ? n.length : typeof n === 'number' ? n : null;
  });

  async function submit() {
    if (busy) return;
    error = null;
    if (code.trim() === '') {
      error = 'Paste the join code from the cluster first.';
      return;
    }
    if (url.trim() === '') {
      error = 'Enter the address of this server for the other nodes.';
      return;
    }
    busy = true;
    try {
      const body: Record<string, unknown> = { code: code.trim(), url: url.trim() };
      if (playUrl.trim() !== '') body.play_url = playUrl.trim();
      if (apiUrl.trim() !== '') body.api_url = apiUrl.trim();
      if (insecure) body.allow_insecure = true;
      joined = await api.post<Joined>('/cluster/join', body);
      code = '';
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

{#if auth.canAdmin}
  <section class="jc" aria-labelledby="{uid}-h">
    <header>
      <h3 id="{uid}-h">Join a cluster</h3>
      <p class="t-meta">Add this server to a cluster. On a node of that cluster choose Add node, make a code and paste it here.</p>
    </header>
    {#if joined}
      <div class="done" role="status" aria-label="Join result">
        <strong>This server joined the cluster as <span class="mono">{joined.node_id}</span>{#if nodeCount !== null} ({nodeCount} {nodeCount === 1 ? 'node' : 'nodes'}){/if}.</strong>
        <p>The cluster section is saved in the config. <strong>Restart gammity</strong> on this server to start as a cluster node.</p>
      </div>
    {:else}
      <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
        <div class="ld-field">
          <label class="ld-label" for="{uid}-code">Join code</label>
          <textarea id="{uid}-code" class="field mono" rows="3" autocomplete="off" spellcheck="false" bind:value={code} placeholder="Paste the join code"></textarea>
        </div>
        <div class="ld-field">
          <label class="ld-label" for="{uid}-url">Address of this server for the other nodes</label>
          <input id="{uid}-url" class="field mono" autocomplete="off" spellcheck="false" bind:value={url} oninput={() => (touched = true)} placeholder="https://this-server:8443" />
          {#if hasListener}
            <p class="ld-hint">Filled in from the address of this dashboard and the port of its cluster listener. Change it when the other nodes reach this server by another name or port.</p>
          {:else}
            <p class="ld-hint">This server has no listener with the cluster role yet. Add one in Settings, Network, or enter the address the cluster listener will have.</p>
          {/if}
        </div>
        <InsecurePairing bind:allow={insecure}>
          {#snippet extra()}
            <div class="ld-field">
              <label class="ld-label" for="{uid}-play">Playback address <span class="opt">(optional)</span></label>
              <input id="{uid}-play" class="field mono" autocomplete="off" spellcheck="false" bind:value={playUrl} placeholder="https://tv.example.com" />
              <p class="ld-hint">Where viewers reach this node, when it delivers streams.</p>
            </div>
            <div class="ld-field">
              <label class="ld-label" for="{uid}-api">Dashboard address <span class="opt">(optional)</span></label>
              <input id="{uid}-api" class="field mono" autocomplete="off" spellcheck="false" bind:value={apiUrl} placeholder="https://this-server:8000" />
              <p class="ld-hint">Lets other nodes link to this node's dashboard.</p>
            </div>
          {/snippet}
        </InsecurePairing>
        {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
        <div class="ld-row"><button type="submit" class="btn primary" disabled={busy}>{busy ? 'Joining' : 'Join cluster'}</button></div>
      </form>
    {/if}
  </section>
{/if}

<style>
  .jc {
    display: flex;
    flex-direction: column;
    gap: var(--s-3);
    max-width: 640px;
    padding: var(--s-4);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    background: var(--paper);
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  header p {
    margin: 2px 0 0;
  }
  textarea {
    resize: vertical;
    min-height: 64px;
  }
  .opt {
    color: var(--ink-3);
    font-weight: 400;
  }
  .done {
    padding: var(--s-3);
    border-left: 3px solid var(--onair);
    background: var(--sunk);
  }
  .done p {
    margin: var(--s-1) 0 0;
  }
</style>
