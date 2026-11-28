<script lang="ts">
  // The login page: shown instead of the dashboard while nobody is logged in.
  import { auth } from '../lib/auth.svelte';
  import { ApiFailure, errorText } from '../lib/api';
  import Brand from '../lib/components/Brand.svelte';

  let user = $state('');
  let password = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = null;
    try {
      await auth.login(user.trim(), password);
      password = '';
    } catch (e) {
      if (e instanceof ApiFailure && e.status === 429) {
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
</script>

<div class="wrap">
  <form class="panel card" onsubmit={submit} aria-labelledby="login-title">
    <div class="brand" aria-hidden="true">
      <Brand part="mark" height={30} />
      <Brand part="word" height={28} />
    </div>
    <h1 id="login-title">Sign in</h1>
    <label>
      <span>User name</span>
      <input class="field" type="text" name="username" autocomplete="username" required bind:value={user} />
    </label>
    <label>
      <span>Password</span>
      <input
        class="field"
        type="password"
        name="password"
        autocomplete="current-password"
        required
        bind:value={password}
      />
    </label>
    {#if error}
      <p class="error" role="alert">{error}</p>
    {/if}
    <button type="submit" class="btn primary" disabled={busy || !user || !password}>
      {busy ? 'Signing in…' : 'Sign in'}
    </button>
  </form>
</div>

<style>
  .wrap {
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
    max-width: 360px;
    padding: 28px 24px 24px;
    box-sizing: border-box;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--ink);
  }
  h1 {
    margin: 4px 0 2px;
    font-size: 18px;
    font-weight: 600;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 5px;
    font-size: 13.5px;
    font-weight: 500;
    color: var(--muted);
  }
  .field {
    width: 100%;
    box-sizing: border-box;
    min-height: 36px;
  }
  .error {
    margin: 0;
    color: var(--alarm);
    font-size: 13.5px;
  }
  .btn {
    min-height: 36px;
    margin-top: 4px;
  }
</style>
