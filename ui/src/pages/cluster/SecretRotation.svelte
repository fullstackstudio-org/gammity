<script lang="ts">
  // Cluster key: the key the nodes sign their requests with is rotated by gammity itself (the
  // controller, on a schedule), so this block only says when it changed and when it changes
  // next, with one action for "I think it leaked": Rotate now. Nodes that were away longer than
  // the grace period get a one-step way back (a re-join code made here, pasted there).
  // It reads `GET /cluster/secret/rotation`, every 2 s while a rotation runs.
  import { onMount } from 'svelte';
  import { api, errorText } from '../../lib/api';
  import { auth } from '../../lib/auth.svelte';
  import { copyText } from '../../lib/clipboard';
  import { dateTime } from '../../lib/format';
  import { keyLine, keyRotating, readCode, type CreatedCode, type KeyView } from '../../lib/pairing';
  import { toasts } from '../../lib/toast.svelte';
  import Modal from '../../lib/components/Modal.svelte';
  import './cluster.css';

  let view = $state.raw<KeyView | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let askOpen = $state(false);
  let revoke = $state(false);
  // A re-join code made here for another node, shown once.
  let made = $state.raw<CreatedCode | null>(null);
  let madeOpen = $state(false);
  // A re-join code pasted on a node that is locked out.
  let pasted = $state('');
  const uid = $props.id();

  const rotating = $derived(keyRotating(view));
  const waiting = $derived(Object.entries(view?.rotation?.waiting ?? {}));

  async function load() {
    try {
      view = await api.get<KeyView>('/cluster/secret/rotation');
    } catch {
      // Not a cluster member (409 no_cluster) or no access: the block stays out of the way.
      if (!rotating) view = null;
    }
  }

  onMount(() => {
    void load();
  });

  $effect(() => {
    if (!rotating) return;
    const timer = window.setInterval(() => void load(), 2000);
    return () => window.clearInterval(timer);
  });

  function openRotate() {
    error = null;
    revoke = false;
    askOpen = true;
  }

  async function rotate() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      view = await api.post<KeyView>('/cluster/secret/rotate', { revoke_previous: revoke });
      askOpen = false;
      toasts.show('ok', 'The cluster key is being rotated.');
      await load();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }

  async function makeRejoinCode(node: string) {
    if (busy) return;
    busy = true;
    try {
      const body: Record<string, unknown> = { node_id: node, rejoin: true };
      if (view?.own_url?.startsWith('http://')) body.allow_insecure = true;
      made = await api.post<CreatedCode>('/cluster/join-codes', body);
      madeOpen = true;
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      busy = false;
    }
  }

  async function rejoin() {
    if (busy || !view?.own_url) return;
    const reading = readCode(pasted);
    if (!reading.ok) {
      toasts.show('bad', reading.problem);
      return;
    }
    busy = true;
    try {
      const body: Record<string, unknown> = { code: pasted.trim(), url: view.own_url, rejoin: true };
      if (!reading.info.pinned) body.allow_insecure = true;
      await api.post('/cluster/join', body);
      pasted = '';
      toasts.show('ok', 'This node joined the cluster again.');
      await load();
    } catch (e) {
      toasts.show('bad', errorText(e));
    } finally {
      busy = false;
    }
  }
</script>

{#if auth.canAdmin && view}
  <section class="cl-blk key" aria-labelledby="{uid}-h" data-rotating={rotating}>
    <header class="cl-bh">
      <div>
        <h3 id="{uid}-h">Cluster key</h3>
        <p class="line" data-key-line>{keyLine(view, dateTime)}</p>
      </div>
      {#if view.can_rotate || rotating}
        <button type="button" class="btn" disabled={rotating || busy} onclick={openRotate}>{rotating ? 'Rotating…' : 'Rotate now'}</button>
      {/if}
    </header>

    {#if view.env || view.paused}<p class="t-meta" role="note">{view.paused}</p>{/if}
    {#if rotating && waiting.length > 0}
      <p class="t-meta" role="status">Waiting for {waiting.map(([n, e]) => (e ? `${n} (${e})` : n)).join(', ')}.</p>
    {/if}

    {#if view.locked_out}
      <div class="cl-note bad" role="alert">
        <p><strong>The other nodes no longer accept this node's cluster key.</strong> It was probably away longer than the {view.grace_days}-day grace period. On another node, make a re-join code for this node (Cluster key, Make re-join code) and paste it here.</p>
        <form class="rejoin" onsubmit={(e) => { e.preventDefault(); void rejoin(); }}>
          <input class="mono" aria-label="Re-join code" placeholder="gmj1-…" bind:value={pasted} autocomplete="off" spellcheck="false" />
          <button type="submit" class="btn primary" disabled={busy || pasted.trim() === ''}>Join again</button>
        </form>
      </div>
    {:else if view.needs_rejoin.length > 0}
      <ul class="cl-note bad needs" role="alert" aria-label="Nodes that need to join again">
        {#each view.needs_rejoin as node (node)}
          <li data-node={node}>
            <span><strong class="mono">{node}</strong> does not accept the cluster key: it needs to join again.</span>
            <button type="button" class="btn" disabled={busy} onclick={() => void makeRejoinCode(node)}>Make re-join code</button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}

<Modal title="Rotate the cluster key now?" bind:open={askOpen}>
  <p>The controller makes a new key and every node switches to it by itself. Nothing needs a restart, and no key is shown or typed.</p>
  <p class="t-meta">The old key stays accepted for {view?.grace_days ?? 7} days, so a node that is off now catches up when it is back.</p>
  <label class="chk">
    <input type="checkbox" bind:checked={revoke} />
    <span>The key may have leaked: stop accepting the old key at once. Nodes that are off now must join again.</span>
  </label>
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (askOpen = false)}>Cancel</button>
    <button type="button" class="btn primary" class:danger={revoke} disabled={busy} onclick={() => void rotate()}>Rotate now</button>
  {/snippet}
</Modal>

<Modal title="Re-join code for {made?.target ?? ''}" bind:open={madeOpen}>
  {#if made}
    <p>Paste this code on <strong class="mono">{made.target}</strong>, in its Cluster key block. It works once, until {dateTime(made.expires_ms)}.</p>
    <p class="code mono" data-code>{made.code}</p>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (madeOpen = false)}>Done</button>
    <button type="button" class="btn primary" onclick={() => made && void copyText(made.code, 'Re-join code copied.')}>Copy code</button>
  {/snippet}
</Modal>

<style>
  .line {
    color: var(--ink-2);
  }
  .needs {
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .needs li,
  .rejoin {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-2);
  }
  .rejoin input {
    flex: 1 1 240px;
    min-width: 0;
  }
  .chk {
    display: flex;
    gap: var(--s-2);
    align-items: flex-start;
  }
  .code {
    margin: 0;
    padding: var(--s-2) var(--s-3);
    border: 1px solid var(--line);
    border-radius: var(--r-panel);
    word-break: break-all;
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
