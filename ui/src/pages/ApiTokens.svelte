<script lang="ts">
  // Settings, Access: makes an API token for scripts and other dashboards (`POST /tokens`). The
  // server makes the token and stores only its hash; the token itself is shown here once.
  import { api, errorText } from '../lib/api';
  import type { ConfigView } from '../lib/api-types';
  import { numberedId } from '../lib/ids';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import CopyField from '../lib/components/CopyField.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import './link/drawer.css';

  type TokenRole = 'admin' | 'operator' | 'observer';
  const ROLES: { key: TokenRole; label: string; text: string }[] = [
    { key: 'observer', label: 'Observer', text: 'Read-only access; secrets stay hidden.' },
    { key: 'operator', label: 'Operator', text: 'Can restart streams, switch inputs and close sessions.' },
    { key: 'admin', label: 'Administrator', text: 'Full access, including the config and users.' },
  ];

  const uid = $props.id();
  const taken = $derived(((live.configRaw as { api_tokens?: { name: string }[] } | null)?.api_tokens ?? []).map((t) => t.name));

  let open = $state(false);
  let name = $state('');
  let role = $state<TokenRole>('operator');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let created = $state.raw<{ name: string; role: string; token: string } | null>(null);

  function start() {
    name = numberedId('token', taken);
    role = 'operator';
    error = null;
    created = null;
    open = true;
  }

  async function submit() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      // The token is added to the config, so it goes with the revision the config has now.
      const current = await api.read<ConfigView>('/config');
      const body: Record<string, unknown> = { role, revision: current.data.status.revision };
      if (name.trim() !== '') body.name = name.trim();
      created = await api.post<{ name: string; role: string; token: string }>('/tokens', body);
      toasts.show('ok', `Token ${created.name} made.`);
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<section class="tk" aria-labelledby="{uid}-h">
  <div>
    <h3 id="{uid}-h">Create a token</h3>
    <p class="t-meta">Make a token for a script or another dashboard. It is shown once; only a hash of it is kept.</p>
  </div>
  <button type="button" class="btn primary" disabled={!live.canEditConfig} onclick={start}><Icon name="plus" size={15} /> Create token</button>
</section>

<Modal title={created ? 'Your new token' : 'Create an API token'} bind:open>
  {#if created}
    <div class="ld-form">
      <div class="ld-field">
        <span class="ld-label">Token <span class="mono">{created.name}</span></span>
        <CopyField value={created.token} label="API token" what="Token copied." />
      </div>
      <p class="ld-hint"><strong>Shown this once.</strong> Copy it now: only a hash is kept, so it cannot be shown again. Send it as <span class="mono">Authorization: Bearer &lt;token&gt;</span>.</p>
    </div>
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void submit())}>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-name">Name</label>
        <input id="{uid}-name" class="field mono" autocomplete="off" spellcheck="false" bind:value={name} placeholder="ci" />
        <p class="ld-hint">Says what the token is for. It shows in the audit log.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-role">Role</label>
        <select id="{uid}-role" class="field" bind:value={role}>
          {#each ROLES as r (r.key)}<option value={r.key}>{r.label}</option>{/each}
        </select>
        <p class="ld-hint">{ROLES.find((r) => r.key === role)?.text}</p>
      </div>
      {#if error}<p class="ld-err" role="alert">{error}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">Create</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if created}
      <button type="button" class="btn primary" onclick={() => (open = false)}>I have copied it</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (open = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={busy} onclick={() => void submit()}>{busy ? 'Creating' : 'Create token'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .tk {
    display: flex;
    align-items: flex-end;
    justify-content: space-between;
    gap: var(--s-3);
    flex-wrap: wrap;
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
  }
  p {
    margin: 2px 0 0;
  }
</style>
