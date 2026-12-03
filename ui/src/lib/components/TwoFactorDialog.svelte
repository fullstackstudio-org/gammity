<script lang="ts">
  // "Two-factor authentication" of the own account: shows whether it is on, turns it on (the
  // authenticator setup) or off (password plus a code). Opened from the user menu, separate
  // from the password dialog.
  import type { MeInfo } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { toasts } from '../toast.svelte';
  import Modal from './Modal.svelte';
  import TwoFactorSetup from './TwoFactorSetup.svelte';

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let twoFactor = $state<boolean | null>(null);
  let enrolling = $state(false);
  let disablePassword = $state('');
  let disableCode = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load() {
    try {
      twoFactor = (await api.get<MeInfo>('/auth/me')).two_factor_enabled ?? false;
    } catch {
      twoFactor = null;
    }
  }

  $effect(() => {
    if (open) {
      enrolling = false;
      disablePassword = '';
      disableCode = '';
      error = null;
      void load();
    }
  });

  async function turnOff() {
    error = null;
    busy = true;
    try {
      await api.post('/auth/2fa/disable', { password: disablePassword, code: disableCode.trim() });
      await auth.check();
      toasts.show('ok', 'Two-factor authentication is off.');
      disablePassword = '';
      disableCode = '';
      await load();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'wrong_password') error = 'The password is not correct.';
      else if (e instanceof ApiFailure && e.code === 'invalid_code') error = 'The code is not correct or was used already.';
      else if (e instanceof ApiFailure && e.status === 429) error = 'Too many attempts. Wait a minute and try again.';
      else if (e instanceof ApiFailure && e.code === 'two_factor_required')
        error = 'This server requires two-factor authentication for your account.';
      else error = errorText(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal title="Two-factor authentication" bind:open>
  {#if twoFactor === null}
    <p class="hint">The status could not be read.</p>
  {:else if enrolling}
    <TwoFactorSetup
      ondone={() => {
        enrolling = false;
        void load();
      }}
      oncancel={() => (enrolling = false)}
    />
  {:else if twoFactor}
    <form
      class="stack"
      id="tfa-off-form"
      onsubmit={(e) => {
        e.preventDefault();
        if (disablePassword !== '' && disableCode.trim() !== '') void turnOff();
      }}
    >
      <p>On: sign-in asks for a code from your authenticator app. To turn it off, confirm with your password and a code.</p>
      <label class="lbl">
        <span>Password</span>
        <input class="field" type="password" autocomplete="current-password" bind:value={disablePassword} />
      </label>
      <label class="lbl">
        <span>Code from the app</span>
        <input class="field" inputmode="numeric" autocomplete="one-time-code" bind:value={disableCode} />
        <span class="hint">A recovery code works too.</span>
      </label>
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </form>
  {:else}
    <div class="stack">
      <p>Off. With it on, sign-in also asks for a code from an authenticator app on your phone.</p>
      <div><button type="button" class="btn primary" onclick={() => (enrolling = true)}>Set up</button></div>
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </div>
  {/if}
  {#snippet footer()}
    <button type="button" class="btn" onclick={() => (open = false)}>Close</button>
    {#if twoFactor && !enrolling}
      <button type="submit" form="tfa-off-form" class="btn primary" disabled={busy || disablePassword === '' || disableCode.trim() === ''}>
        {busy ? 'Turning off' : 'Turn off'}
      </button>
    {/if}
  {/snippet}
</Modal>

<style>
  .stack {
    display: flex;
    flex-direction: column;
    gap: 12px;
    font-size: 14px;
  }
  p {
    margin: 0;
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
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
