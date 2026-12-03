<script lang="ts">
  // "Change my password": for every logged-in user. The server checks the current password and
  // hashes the new one. The same form is the "Set a new password" page of an account that must
  // replace its initial password (`forced`). Two-factor authentication has its own dialog
  // (TwoFactorDialog).
  import type { ChangePasswordRequest } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { toasts } from '../toast.svelte';
  import AuthFrame from './AuthFrame.svelte';
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    forced = false,
    onchanged,
  }: { open?: boolean; forced?: boolean; onchanged?: () => void } = $props();

  /** The rule of the server, checked here first so people see it before they send. */
  const MIN_LENGTH = 12;

  let current = $state('');
  let next = $state('');
  let again = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  $effect(() => {
    if (open || forced) {
      current = next = again = '';
      error = null;
    }
  });

  function weakness(password: string): string | null {
    if ([...password].length < MIN_LENGTH) return `Use at least ${MIN_LENGTH} characters; a few words make a good password.`;
    const lower = password.trim().toLowerCase();
    if (lower === 'gammity' || lower === 'admin' || lower === (auth.user ?? '').toLowerCase()) {
      return 'Choose a password that is not gammity, admin or your user name.';
    }
    if (password === current) return 'The new password must differ from the current one.';
    return null;
  }

  async function submit() {
    error = null;
    if (next === '') {
      error = 'Enter a new password.';
      return;
    }
    const weak = weakness(next);
    if (weak) {
      error = weak;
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
      // The server replaced the session (new cookie): fetch its new CSRF token.
      await auth.check();
      toasts.show('ok', 'Password changed.');
      open = false;
      onchanged?.();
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

{#snippet fields()}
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
      <span class="hint">At least {MIN_LENGTH} characters; not gammity, admin or your user name.</span>
    </label>
    <label class="lbl">
      <span>New password again</span>
      <input class="field" type="password" autocomplete="new-password" bind:value={again} required />
    </label>
    {#if error}<p class="error" role="alert">{error}</p>{/if}
    <button type="submit" class="submit" tabindex="-1" aria-hidden="true">Change</button>
  </form>
{/snippet}

{#if forced}
  <AuthFrame title="Set a new password" lead="This account still has its initial password. Choose your own before you continue.">
    {@render fields()}
    <div class="row">
      <button type="submit" form="pw-form" class="btn primary" disabled={busy || current === '' || next === ''}>
        {busy ? 'Saving' : 'Set password'}
      </button>
      <button type="button" class="btn ghost" onclick={() => void auth.logout()}>Sign out</button>
    </div>
  </AuthFrame>
{:else}
  <Modal title="Change my password" bind:open>
    {@render fields()}
    {#snippet footer()}
      <button type="button" class="btn" onclick={() => (open = false)}>Cancel</button>
      <button type="submit" form="pw-form" class="btn primary" disabled={busy || current === '' || next === ''}>
        {busy ? 'Changing' : 'Change password'}
      </button>
    {/snippet}
  </Modal>
{/if}

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .lbl {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: var(--t-body);
    font-weight: 500;
    color: var(--ink);
    line-height: 20px;
  }
  .hint {
    font-weight: 400;
    font-size: 12.5px;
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
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: var(--s-2);
  }
</style>
