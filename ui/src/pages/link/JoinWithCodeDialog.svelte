<script lang="ts">
  // Link, Join with code: enters a code that another gammity server made with "Add peer"
  // (`POST /link/join`). This server adds that server as an upstream, with the key and the pinned
  // certificate the code carries. Nothing is typed or copied besides the code.
  import { api, errorText } from '../../lib/api';
  import { numberedId } from '../../lib/ids';
  import { idProblem } from '../../lib/link';
  import InsecurePairing from '../../lib/components/InsecurePairing.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import './drawer.css';

  interface Joined {
    upstream_id: string;
    peer_id: string;
    publisher: string;
    pinned: boolean;
  }

  let {
    open = $bindable(false),
    taken,
    onjoined,
  }: {
    open: boolean;
    /** Ids of the upstreams that exist. */
    taken: string[];
    onjoined?: () => void;
  } = $props();

  const uid = $props.id();

  let code = $state('');
  let upstreamId = $state('');
  let insecure = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let joined = $state.raw<Joined | null>(null);

  $effect(() => {
    if (!open) return;
    code = '';
    upstreamId = '';
    insecure = false;
    error = null;
    joined = null;
  });

  async function submit() {
    if (busy) return;
    error = null;
    if (code.trim() === '') {
      error = 'Paste the join code first.';
      return;
    }
    const wanted = upstreamId.trim();
    const bad = wanted === '' ? null : idProblem(wanted, taken, 'upstream');
    if (bad) {
      error = bad;
      return;
    }
    busy = true;
    try {
      const body: Record<string, unknown> = { code: code.trim() };
      if (wanted !== '') body.upstream_id = wanted;
      if (insecure) body.allow_insecure = true;
      joined = await api.post<Joined>('/link/join', body);
      onjoined?.();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Join with a code" bind:open>
  {#if joined}
    <div class="ld-form" role="status">
      <p><strong>Joined.</strong> This server now reads from <span class="mono">{joined.publisher}</span> as the upstream <span class="mono">{joined.upstream_id}</span>, using the peer id <span class="mono">{joined.peer_id}</span> there.</p>
      {#if joined.pinned}
        <p class="ld-hint">The certificate of that server is pinned, so only that server is trusted.</p>
      {:else}
        <p class="ld-hint">The connection is not pinned to a certificate (insecure pairing).</p>
      {/if}
    </div>
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
      <p class="ld-hint">On the other gammity server choose Add peer, make a code and paste it here. This server then reads streams from it.</p>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-code">Join code</label>
        <textarea id="{uid}-code" class="field mono" rows="3" autocomplete="off" spellcheck="false" bind:value={code} placeholder="Paste the join code"></textarea>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-id">Upstream id <span class="opt">(optional)</span></label>
        <input id="{uid}-id" class="field mono" autocomplete="off" spellcheck="false" bind:value={upstreamId} placeholder={numberedId('upstream', taken)} />
        <p class="ld-hint">How this server names the other one. Left empty, it is named after that server.</p>
      </div>
      <InsecurePairing bind:allow={insecure} />
      {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">Join</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if joined}
      <button type="button" class="btn primary" onclick={() => (open = false)}>Done</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={() => void submit()}>{busy ? 'Joining' : 'Join'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  textarea {
    resize: vertical;
    min-height: 64px;
  }
  .opt {
    color: var(--ink-3);
    font-weight: 400;
  }
  p {
    margin: 0;
  }
</style>
