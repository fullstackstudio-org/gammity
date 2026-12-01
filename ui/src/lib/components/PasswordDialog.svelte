<script lang="ts">
  // "Change my password": for every logged-in user. The server checks the current password and
  // hashes the new one. The same form is the "Set a new password" page of an account that must
  // replace its initial password (`forced`), and the dialog also turns two-factor
  // authentication on or off for the own account.
  import type { ChangePasswordRequest, MeInfo } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';
  import { toasts } from '../toast.svelte';
  import Modal from './Modal.svelte';
  import TwoFactorSetup from './TwoFactorSetup.svelte';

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

  // Two-factor authentication of the own account.
  let twoFactor = $state<boolean | null>(null);
  let enrolling = $state(false);
  let disablePassword = $state('');
  let disableCode = $state('');
  let tfaError = $state<string | null>(null);

  async function loadTwoFactor() {
    try {
      twoFactor = (await api.get<MeInfo>('/auth/me')).two_factor_enabled ?? false;
    } catch {
      twoFactor = null;
    }
  }

  $effect(() => {
    if (open || forced) {
      current = next = again = '';
      error = null;
      enrolling = false;
      disablePassword = '';
      disableCode = '';
      tfaError = null;
      if (!forced) void loadTwoFactor();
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

  async function disableTwoFactor() {
    tfaError = null;
    busy = true;
    try {
      await api.post('/auth/2fa/disable', { password: disablePassword, code: disableCode.trim() });
      await auth.check();
      toasts.show('ok', 'Two-factor authentication is off.');
      disablePassword = '';
      disableCode = '';
      await loadTwoFactor();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'wrong_password') tfaError = 'The password is not correct.';
      else if (e instanceof ApiFailure && e.code === 'invalid_code')
        tfaError = 'The code is not correct or was used already.';
      else if (e instanceof ApiFailure && e.status === 429) tfaError = 'Too many attempts. Wait a minute and try again.';
      else if (e instanceof ApiFailure && e.code === 'two_factor_required')
        tfaError = 'This server requires two-factor authentication for your account.';
      else tfaError = errorText(e);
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
  <div class="forced">
    <div class="panel card">
      <h1>Set a new password</h1>
      <p>This account still has its initial password. Choose your own before you continue.</p>
      {@render fields()}
      <div class="row">
        <button type="submit" form="pw-form" class="btn primary" disabled={busy || current === '' || next === ''}>
          {busy ? 'Saving' : 'Set password'}
        </button>
        <button type="button" class="btn" onclick={() => void auth.logout()}>Sign out</button>
      </div>
    </div>
  </div>
{:else}
  <Modal title="Change my password" bind:open>
    {@render fields()}
    <section class="tfa" aria-labelledby="tfa-title">
      <h2 id="tfa-title">Two-factor authentication</h2>
      {#if twoFactor === null}
        <p class="hint">The status could not be read.</p>
      {:else if enrolling}
        <TwoFactorSetup
          ondone={() => {
            enrolling = false;
            void loadTwoFactor();
          }}
          oncancel={() => (enrolling = false)}
        />
      {:else if twoFactor}
        <p>On: sign-in asks for a code from your authenticator app.</p>
        <div class="row">
          <label class="lbl">
            <span>Password, to turn it off</span>
            <input class="field" type="password" autocomplete="current-password" bind:value={disablePassword} />
          </label>
          <label class="lbl">
            <span>Code from the app (or a recovery code)</span>
            <input class="field" inputmode="numeric" autocomplete="one-time-code" bind:value={disableCode} />
          </label>
          <button
            type="button"
            class="btn"
            disabled={busy || disablePassword === '' || disableCode.trim() === ''}
            onclick={() => void disableTwoFactor()}
          >
            Turn off
          </button>
        </div>
      {:else}
        <p>Off. With it on, sign-in also asks for a code from an authenticator app on your phone.</p>
        <button type="button" class="btn" onclick={() => (enrolling = true)}>Set up</button>
      {/if}
      {#if tfaError}<p class="error" role="alert">{tfaError}</p>{/if}
    </section>
    {#snippet footer()}
      <button type="button" class="btn" onclick={() => (open = false)}>Close</button>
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
    gap: 4px;
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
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
    gap: 10px;
  }
  .tfa {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 10px;
    margin-top: 18px;
    padding-top: 14px;
    border-top: 1px solid var(--line);
    font-size: 14px;
  }
  .tfa h2 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  .tfa p {
    margin: 0;
  }
  .forced {
    display: grid;
    place-items: center;
    min-height: 100vh;
    padding: 24px 16px;
    box-sizing: border-box;
    background: var(--paper);
  }
  .card {
    display: flex;
    flex-direction: column;
    gap: 14px;
    width: 100%;
    max-width: 380px;
    padding: 28px 24px 24px;
    box-sizing: border-box;
  }
  .card h1 {
    margin: 0;
    font-size: 18px;
    font-weight: 600;
  }
  .card p {
    margin: 0;
  }
</style>
