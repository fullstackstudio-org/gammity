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
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import './link/drawer.css';

  type TokenRole = 'admin' | 'operator' | 'observer';
  const ROLES: { key: TokenRole; label: string; text: string }[] = [
    { key: 'observer', label: 'Observer', text: 'Read-only access; secrets stay hidden.' },
    { key: 'operator', label: 'Operator', text: 'Can restart streams, switch inputs and close sessions.' },
    { key: 'admin', label: 'Administrator', text: 'Full access, including the config and users.' },
  ];

  const uid = $props.id();
  const tokens = $derived(((live.configRaw as { api_tokens?: { name: string; role: string }[] } | null)?.api_tokens ?? []).map((t) => ({ name: t.name, role: t.role })));
  const taken = $derived(tokens.map((t) => t.name));
  const roleLabel = (r: string) => ROLES.find((x) => x.key === r)?.label ?? r;

  let revokeOpen = $state(false);
  let revokeFor = $state<string | null>(null);
  let revoking = $state(false);

  /** Removes the token from `api_tokens` with a normal config write (If-Match on the current revision). */
  async function revoke() {
    if (!revokeFor || revoking) return;
    revoking = true;
    try {
      const reply = await api.read<ConfigView>('/config');
      const config = structuredClone((reply.data.config ?? {}) as Record<string, unknown>);
      const list = (config.api_tokens as { name: string }[] | undefined) ?? [];
      config.api_tokens = list.filter((t) => t.name !== revokeFor);
      await api.change('PUT', '/config', reply.data.status.revision, config);
      toasts.show('ok', `Token ${revokeFor} revoked.`);
      revokeOpen = false;
    } catch (e) {
      toasts.show('bad', `Token not revoked: ${errorText(e)}`, 8000);
    } finally {
      revoking = false;
    }
  }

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

<PageHeader title="API tokens" context="For scripts and other dashboards. A token is shown once; only a hash is kept.">
  {#snippet actions()}
    <button type="button" class="btn primary" disabled={!live.canEditConfig} onclick={start}><Icon name="plus" size={15} /> Create token</button>
  {/snippet}
</PageHeader>

{#if tokens.length === 0}
  <EmptyState art="drm" title="No API tokens yet." text="Create one for a script or another dashboard to call the API." />
{:else}
  <div class="list">
    <table class="ut" aria-label="API tokens">
      <thead>
        <tr>
          <th class="c-name">Token</th>
          <th>Role</th>
          <th class="c-act"><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        {#each tokens as t (t.name)}
          <tr>
            <td class="c-name">
              <div class="who">
                <span class="avatar" aria-hidden="true"><Icon name="key" size={14} /></span>
                <strong class="nm mono">{t.name}</strong>
              </div>
            </td>
            <td>{roleLabel(t.role)}</td>
            <td class="c-act">
              <div class="rl-acts">
                <button
                  type="button"
                  class="rl-ibtn"
                  title="Revoke {t.name}"
                  aria-label="Revoke token {t.name}"
                  disabled={!live.canEditConfig || revoking}
                  onclick={() => ((revokeFor = t.name), (revokeOpen = true))}
                >
                  <Icon name="trash" size={17} />
                </button>
              </div>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}

<Modal title={`Revoke ${revokeFor ?? 'token'}?`} bind:open={revokeOpen}>
  <p class="plain">Anything that uses this token stops working at once. This cannot be undone.</p>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (revokeOpen = false)}>Cancel</button>
    <button type="button" class="btn danger solid" data-confirm-action disabled={revoking} onclick={() => void revoke()}>Revoke token</button>
  {/snippet}
</Modal>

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
  .list {
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    background: var(--paper);
  }
  .ut {
    width: 100%;
    border-collapse: collapse;
  }
  .ut th {
    padding: 10px var(--s-4);
    background: var(--sunk);
    border-bottom: 1px solid var(--line);
    text-align: left;
    vertical-align: middle;
    font-size: var(--t-small);
    font-weight: 600;
    color: var(--ink-2);
  }
  .ut th:first-child {
    border-top-left-radius: calc(var(--r-dialog) - 1px);
  }
  .ut th:last-child {
    border-top-right-radius: calc(var(--r-dialog) - 1px);
  }
  .ut td {
    padding: 10px var(--s-4);
    vertical-align: middle;
    font-size: var(--t-body);
    line-height: 20px;
    border-bottom: 1px solid var(--line);
  }
  .ut tbody tr:last-child td {
    border-bottom: 0;
  }
  .ut tbody tr:hover td {
    background: var(--frame-bg);
  }
  .ut .c-name {
    width: 55%;
  }
  .ut .c-act {
    width: 1%;
    white-space: nowrap;
    text-align: right;
  }
  .who {
    display: flex;
    align-items: center;
    gap: var(--s-3);
    min-width: 0;
  }
  .avatar {
    flex: none;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: var(--navy-tint);
    color: var(--navy);
  }
  .nm {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .plain {
    margin: 0;
  }
</style>
