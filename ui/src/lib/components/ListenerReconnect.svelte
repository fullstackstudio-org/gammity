<script lang="ts">
  // Lock-out protection of listener changes. After a save that moves or changes the listener
  // this page uses, the server keeps the change only when someone confirms it from a new address
  // within the window (60 s); otherwise it restores the previous listeners by itself. This dialog
  // counts down and links to the new addresses. On a new address it confirms: from the token in
  // the link, or, when the server says a change waits and this page came in on a new listener,
  // after asking.
  import { onDestroy, onMount } from 'svelte';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { listenerChange } from '../listenerchange.svelte';
  import { toasts } from '../toast.svelte';
  import { hashWithoutToken, reconnectUrls, secondsLeft, tokenFromHash, type ListenerChange } from '../tlsview';
  import Modal from './Modal.svelte';

  let open = $state(false);
  let now = $state(Date.now());
  let confirming = $state(false);
  let failure = $state<string | null>(null);

  const change = $derived(listenerChange.change);
  const left = $derived(change ? secondsLeft(change.expires_at_ms, now) : 0);
  const urls = $derived(change ? reconnectUrls(change, { hostname: location.hostname }) : []);

  $effect(() => {
    open = change !== null;
  });
  $effect(() => {
    if (!open && listenerChange.change) listenerChange.dismiss();
  });

  let timer: ReturnType<typeof setInterval> | undefined;
  onMount(() => {
    timer = setInterval(() => (now = Date.now()), 250);
    void arrive();
  });
  onDestroy(() => clearInterval(timer));

  /** On load: confirm with the token of the link, or offer to keep a change that waits. */
  async function arrive() {
    if (!auth.canAdmin) return;
    const token = tokenFromHash(location.hash);
    if (token) {
      history.replaceState(null, '', hashWithoutToken(location.hash) || '#/');
      await confirm(token, true);
      return;
    }
    try {
      const reply = await api.get<{ pending: ListenerChange | null }>('/config/listeners/pending');
      if (reply.pending?.confirmable_here) listenerChange.show(reply.pending, false);
    } catch {
      // Older servers have no such route; nothing waits then.
    }
  }

  async function confirm(token: string, quiet = false) {
    confirming = true;
    failure = null;
    try {
      await api.post('/config/listeners/confirm', { token });
      toasts.show('ok', 'Listener change kept. This address works.');
      listenerChange.dismiss();
    } catch (e) {
      failure = errorText(e);
      if (quiet) toasts.show('warn', `The listener change was not confirmed: ${failure}`, 9000);
    } finally {
      confirming = false;
    }
  }
</script>

{#if change}
  <Modal title={listenerChange.own ? 'Reconnect on the new address' : 'Keep the new listener?'} bind:open>
    {#if listenerChange.own}
      {#if left > 0}
        <p>
          Saved. This change moves or changes the listener this page uses (<span class="mono">{change.from}</span>).
          Open the dashboard on a new address within <strong class="num" data-countdown>{left} s</strong> and sign in if it asks: that keeps the change.
        </p>
        <p class="t-small muted">Nobody confirms in time? gammity puts the previous listeners back by itself, so this address works again.</p>
        {#if urls.length > 0}
          <ul class="urls" aria-label="New addresses">
            {#each urls as u (u.bind)}
              <li><a class="btn primary" href={u.url} data-bind={u.bind}>Open {u.url.split('/#')[0]}</a></li>
            {/each}
          </ul>
        {:else}
          <p class="warn">None of the new listeners serves the dashboard, so nobody can confirm from the dashboard. The previous listeners come back when the time is up.</p>
        {/if}
      {:else}
        <p role="status">Time is up and nobody confirmed. gammity is putting the previous listeners back; this page works again in a few seconds.</p>
      {/if}
    {:else}
      <p>
        A listener change waits for confirmation (<strong class="num" data-countdown>{left} s</strong> left). This page came in on one of the new listeners, so they work.
      </p>
      {#if failure}<p class="bad" role="alert">{failure}</p>{/if}
    {/if}
    {#snippet footer()}
      {#if listenerChange.own}
        <button type="button" class="btn ghost" onclick={() => (open = false)}>Close</button>
      {:else}
        <button type="button" class="btn ghost" onclick={() => (open = false)}>Let it roll back</button>
        <button type="button" class="btn primary" disabled={confirming || left === 0} onclick={() => change && confirm(change.token)}>
          {confirming ? 'Keeping' : 'Keep the change'}
        </button>
      {/if}
    {/snippet}
  </Modal>
{/if}

<style>
  [data-countdown] {
    white-space: nowrap;
  }
  .urls {
    list-style: none;
    margin: var(--s-3) 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .urls a {
    overflow-wrap: anywhere;
  }
  .muted {
    color: var(--ink-2);
  }
  .warn {
    color: var(--warn);
  }
  .bad {
    color: var(--alarm);
  }
</style>
