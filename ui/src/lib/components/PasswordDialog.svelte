<script lang="ts">
  // "Change my password": for every logged-in user. The server checks the current password and
  // hashes the new one.
  import type { ChangePasswordRequest } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { toasts } from '../toast.svelte';
  import Modal from './Modal.svelte';

  let { open = $bindable(false) }: { open: boolean } = $props();

  let current = $state('');
  let next = $state('');
  let again = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  $effect(() => {
    if (open) {
      current = next = again = '';
      error = null;
    }
  });

  async function submit() {
    error = null;
    if (next === '') {
      error = 'Enter a new password.';
      return;
    }
    if (next !== again) {
      error = 'The two new passwords are not the same.';
      return;
    }
    busy = true;
    try {
      const body: ChangePasswordRequest = { current_password: current, new_password: next };
      await api.post('/auth/password', body);
      toasts.show('ok', 'Password changed.');
      open = false;
    } catch (e) {
      error =
        e instanceof ApiFailure && e.code === 'wrong_password'
          ? 'The current password is not correct.'
          : errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Change my password" bind:open>
  <form
    id="pw-form"
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      void submit();
    }}
  >
    <label class="lbl">
      <span>Current password</span>
      <input class="field" type="password" autocomplete="current-password" bind:value={current} required />
    </label>
    <label class="lbl">
      <span>New password</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={next} required />
    </label>
    <label class="lbl">
      <span>New password again</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={again} required />
    </label>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <button type="submit" class="submit" tabindex="-1" aria-hidden="true">Change</button>
  </form>
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
    <button type="submit" form="pw-form" class="btn primary" disabled={busy || current === '' || next === ''}>
      {busy ? 'Changing' : 'Change password'}
    </button>
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
  }
  .error {
    margin: 0;
    color: var(--alarm);
    font-size: 13.5px;
  }
  .submit {
    display: none;
  }
</style>
