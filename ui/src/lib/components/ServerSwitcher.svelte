<script lang="ts">
  // The server switcher in the top bar: this server or one of `ui.servers`. A server whose token
  // the user may not see (or that has none in the config) asks for one.
  import { servers } from '../servers.svelte';
  import { target } from '../target.svelte';
  import { toasts } from '../toast.svelte';
  import Modal from './Modal.svelte';

  let busy = $state(false);
  let tokenOpen = $state(false);
  let token = $state('');

  const value = $derived(target.name ?? '');

  /** The value of the "All servers" entry of the list. */
  const ALL = '\u0000all';

  async function choose(name: string, select: HTMLSelectElement) {
    if (name === ALL) {
      select.value = value;
      window.location.hash = '#/servers';
      return;
    }
    busy = true;
    try {
      await servers.select(name === '' ? null : name);
    } finally {
      busy = false;
    }
    if (servers.needsToken) {
      token = '';
      tokenOpen = true;
    } else if (servers.error) {
      toasts.show('bad', servers.error);
    } else {
      toasts.show('ok', name === '' ? 'Showing this server' : `Showing ${name}`, 3000);
    }
  }

  async function useToken(event: SubmitEvent) {
    event.preventDefault();
    const server = servers.needsToken;
    if (!server || token.trim() === '') return;
    busy = true;
    try {
      await servers.select(server.name, token.trim());
    } finally {
      busy = false;
    }
    if (servers.error) {
      toasts.show('bad', servers.error);
    } else {
      tokenOpen = false;
      toasts.show('ok', `Showing ${server.name}`, 3000);
    }
  }
</script>

<label class="srv" class:remote={target.remote}>
  <span class="sr">Server</span>
  <select
    {value}
    disabled={busy}
    onchange={(e) => void choose(e.currentTarget.value, e.currentTarget)}
    title={target.remote ? `Showing ${target.name} (${target.base})` : 'Showing this server'}
  >
    <option value="">This server</option>
    {#each servers.list as s (s.name)}
      <option value={s.name}>{s.name}</option>
    {/each}
    <option value={ALL}>All servers…</option>
  </select>
</label>

<Modal title="API token for {servers.needsToken?.name ?? 'the server'}" bind:open={tokenOpen}>
  <form class="tok" onsubmit={useToken}>
    <p>
      Paste an API token of {servers.needsToken?.name}
      (<span class="mono">gammity token create</span> on that server). It is kept in this tab only
      and sent to that server only.
    </p>
    <input
      type="password"
      autocomplete="off"
      spellcheck="false"
      aria-label="API token"
      placeholder="gmt_…"
      bind:value={token}
    />
    <div class="row">
      <button type="button" class="btn" onclick={() => (tokenOpen = false)}>Cancel</button>
      <button type="submit" class="btn primary" disabled={busy || token.trim() === ''}>Show the server</button>
    </div>
  </form>
</Modal>

<style>
  .srv {
    position: relative;
    display: inline-flex;
    flex: none;
  }
  .srv select {
    height: 30px;
    max-width: 180px;
    padding: 0 8px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    color: var(--ink);
    font: inherit;
    font-size: 13.5px;
  }
  .srv.remote select {
    border-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .tok {
    display: grid;
    gap: 12px;
  }
  .tok p {
    color: var(--muted);
    font-size: 14px;
  }
  .tok input {
    height: 34px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--surface);
    color: var(--ink);
    font: inherit;
  }
  .row {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }
</style>
