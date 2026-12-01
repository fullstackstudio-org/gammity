<script lang="ts">
  // The login page: shown instead of the dashboard while nobody is logged in. Two steps: the name
  // and password, then (for accounts with two-factor authentication) the code of the authenticator
  // app or a recovery code.
  import { auth } from '../lib/auth.svelte';
  import { api, ApiFailure, errorText } from '../lib/api';
  import type { MeInfo } from '../lib/api-types';
  import AuthFrame from '../lib/components/AuthFrame.svelte';

  let user = $state('');
  let password = $state('');
  // Second step for accounts with two-factor authentication: the code of the app (or a
  // recovery code), sent together with the name and password again.
  let needCode = $state(false);
  let code = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = null;
    try {
      if (needCode) {
        await api.post<MeInfo>('/auth/login', { user: user.trim(), password, code: code.trim() });
        await auth.check();
        if (auth.status !== 'ready') {
          await auth.logout();
          error = 'This account may only play streams; it has no access to the dashboard.';
          return;
        }
      } else {
        await auth.login(user.trim(), password);
      }
      password = '';
      code = '';
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'two_factor_required') {
        needCode = true;
      } else if (e instanceof ApiFailure && e.code === 'invalid_code') {
        error = 'The code is not correct or was used already. Wait for the next code and try again.';
      } else if (e instanceof ApiFailure && e.status === 429) {
        error = 'Too many failed attempts. Wait a minute and try again.';
      } else if (e instanceof ApiFailure && e.status === 401) {
        error = 'The user name or password is not correct.';
      } else {
        error = errorText(e);
      }
    } finally {
      busy = false;
    }
  }

  function back() {
    needCode = false;
    code = '';
    password = '';
    error = null;
  }
</script>

<AuthFrame
  title={needCode ? 'Enter your code' : 'Sign in'}
  lead={needCode ? `${user.trim()} has two-factor authentication. Open your authenticator app and type the 6-digit code.` : undefined}
>
  <form onsubmit={submit} aria-label={needCode ? 'Two-factor code' : 'Sign in'}>
    {#if !needCode}
      <label>
        <span>User name</span>
        <input class="field" type="text" name="username" autocomplete="username" required bind:value={user} />
      </label>
      <label>
        <span>Password</span>
        <input class="field" type="password" name="password" autocomplete="current-password" required bind:value={password} />
      </label>
    {:else}
      <label>
        <span>Code from the authenticator app</span>
        <!-- svelte-ignore a11y_autofocus -->
        <input
          class="field code"
          type="text"
          name="code"
          inputmode="numeric"
          autocomplete="one-time-code"
          autofocus
          required
          bind:value={code}
        />
        <span class="hint">Lost your phone? Type one of your recovery codes instead.</span>
      </label>
    {/if}
    {#if error}
      <p class="error" role="alert">{error}</p>
    {/if}
    <button type="submit" class="btn primary" disabled={busy || !user || !password || (needCode && !code.trim())}>
      {busy ? 'Signing in' : needCode ? 'Verify and sign in' : 'Sign in'}
    </button>
    {#if needCode}
      <button type="button" class="btn ghost" onclick={back}>Use another account</button>
    {/if}
  </form>
</AuthFrame>

<style>
  form {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
  }
  .field {
    width: 100%;
    box-sizing: border-box;
    min-height: 36px;
    color: var(--ink);
    font-size: var(--t-body);
  }
  .code {
    letter-spacing: 0.2em;
    font-variant-numeric: tabular-nums;
  }
  .hint {
    font-weight: 400;
    color: var(--ink-3);
  }
  .error {
    margin: 0;
    color: var(--alarm);
    font-size: var(--t-body);
  }
  .btn {
    min-height: 36px;
  }
</style>
