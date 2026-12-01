<script lang="ts">
  // "Signed-in devices": the browsers where this user chose "Keep me signed in". Each can be
  // signed out on its own, or all at once (this browser included). These are sign-outs, not
  // config changes: no review step.
  import type { DevicesRevoked, RememberedDevice, RememberedDevices } from '../api-types';
  import { api, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { dateTime } from '../format';
  import { toasts } from '../toast.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Modal from './Modal.svelte';

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let devices = $state<RememberedDevice[] | null>(null);
  let rememberDays = $state(0);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load() {
    error = null;
    try {
      const reply = await api.get<RememberedDevices>('/auth/devices');
      devices = reply.devices;
      rememberDays = reply.remember_days;
    } catch (e) {
      devices = null;
      error = errorText(e);
    }
  }

  $effect(() => {
    if (open) void load();
  });

  async function signOut(device: RememberedDevice) {
    busy = true;
    try {
      await api.delete<DevicesRevoked>(`/auth/devices/${encodeURIComponent(device.id)}`);
      if (device.current) {
        // This browser's session went with it.
        open = false;
        auth.sessionEnded();
        return;
      }
      toasts.show('ok', `${device.label} is signed out.`);
      await load();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }

  async function signOutEverywhere() {
    busy = true;
    try {
      await api.delete<DevicesRevoked>('/auth/devices');
      open = false;
      auth.sessionEnded();
    } catch (e) {
      error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Signed-in devices" bind:open>
  <p class="lead">
    Browsers where you chose <strong>Keep me signed in</strong>. They come back without your password
    {#if rememberDays > 0}for {rememberDays === 1 ? 'a day' : `${rememberDays} days`} after their last visit.{:else}until the option is turned on again; it is off on this server now.{/if}
    A new password signs out every other device.
  </p>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if devices === null && !error}
    <p class="hint" aria-busy="true">Loading</p>
  {:else if devices && devices.length === 0}
    <p class="hint">No remembered browsers. Tick <em>Keep me signed in</em> when you sign in to add one.</p>
  {:else if devices}
    <ul class="list" aria-label="Signed-in devices">
      {#each devices as device (device.id)}
        <li>
          <div class="what">
            <span class="name">
              {device.label}
              {#if device.current}<span class="tag">This browser</span>{/if}
            </span>
            <span class="meta">Signed in {dateTime(device.created_ms)} · last used {dateTime(device.last_used_ms)}</span>
          </div>
          <button type="button" class="btn small" disabled={busy} onclick={() => void signOut(device)}>Sign out</button>
        </li>
      {/each}
    </ul>
  {/if}
  {#snippet footer()}
    <ConfirmButton
      label="Sign out everywhere"
      confirmText="Sign out every browser, this one too?"
      danger
      busy={busy}
      onconfirm={() => void signOutEverywhere()}
    />
    <button type="button" class="btn" onclick={() => (open = false)}>Close</button>
  {/snippet}
</Modal>

<style>
  .lead {
    margin: 0 0 var(--s-4);
    color: var(--ink-2);
    font-size: var(--t-body);
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
    border-top: 1px solid var(--line);
  }
  .list li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--s-3);
    padding: var(--s-3) 0;
    border-bottom: 1px solid var(--line);
  }
  .what {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .name {
    font-weight: 500;
    color: var(--ink);
  }
  .tag {
    margin-left: var(--s-2);
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
    background: var(--navy-tint);
    border-radius: 4px;
    padding: 1px 6px;
  }
  .meta {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .hint {
    color: var(--ink-3);
  }
  .error {
    margin: 0 0 var(--s-3);
    color: var(--alarm);
  }
</style>
