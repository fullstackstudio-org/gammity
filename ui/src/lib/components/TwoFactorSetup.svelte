<script lang="ts">
  // Setting up two-factor authentication for the signed-in user: the server makes a secret
  // (shown as a QR code and as text), a code of the authenticator app confirms it, and the ten
  // recovery codes are shown once.
  import type { TwoFactorConfirmed, TwoFactorSetupInfo } from '../api-types';
  import { api, ApiFailure, errorText } from '../api';
  import { auth } from '../auth.svelte';

  let { ondone, oncancel }: { ondone: () => void; oncancel?: () => void } = $props();

  let setup = $state<TwoFactorSetupInfo | null>(null);
  let code = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let codes = $state<string[] | null>(null);

  /** The QR code as an image (never inserted as markup). */
  const qrSrc = $derived(
    setup?.qr_svg ? `data:image/svg+xml;base64,${btoa(unescape(encodeURIComponent(setup.qr_svg)))}` : null,
  );
  /** The secret in groups of four, easier to type. */
  const grouped = $derived(setup?.secret.match(/.{1,4}/g)?.join(' ') ?? '');

  async function start() {
    error = null;
    try {
      setup = await api.post<TwoFactorSetupInfo>('/auth/2fa/setup');
    } catch (e) {
      error = errorText(e);
    }
  }

  $effect(() => {
    void start();
  });

  async function confirm(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = null;
    try {
      const done = await api.post<TwoFactorConfirmed>('/auth/2fa/confirm', { code: code.replace(/\s/g, '') });
      codes = done.recovery_codes;
      // The server replaced the session (new cookie): fetch its new CSRF token.
      await auth.check();
    } catch (e) {
      if (e instanceof ApiFailure && e.code === 'invalid_code') {
        error = 'The code is not correct. Check that the time on the phone is right and try the next code.';
      } else if (e instanceof ApiFailure && e.code === 'no_setup') {
        error = 'The setup expired. A new secret was made; scan the new code.';
        code = '';
        void start();
      } else {
        error = errorText(e);
      }
    } finally {
      busy = false;
    }
  }
</script>

<div class="tfa">
  {#if codes}
    <p>Two-factor authentication is on. Keep these recovery codes somewhere safe: each one signs you in once when the phone is not at hand. They are shown only now.</p>
    <ul class="codes mono" aria-label="Recovery codes">
      {#each codes as c (c)}<li>{c}</li>{/each}
    </ul>
    <div class="row">
      <button type="button" class="btn primary" onclick={ondone}>I have saved the codes</button>
    </div>
  {:else if setup}
    <p>Scan the code with an authenticator app (for example FreeOTP, Aegis or Google Authenticator), or type the secret into it.</p>
    {#if qrSrc}<img class="qr" src={qrSrc} alt="QR code for the authenticator app" width="200" height="200" />{/if}
    <p class="secret">Secret: <code class="mono">{grouped}</code></p>
    <form class="row" onsubmit={confirm}>
      <label class="lbl">
        <span>Code from the app</span>
        <input class="field" inputmode="numeric" autocomplete="one-time-code" maxlength="8" bind:value={code} required />
      </label>
      <button type="submit" class="btn primary" disabled={busy || code.trim() === ''}>{busy ? 'Checking' : 'Turn on'}</button>
      {#if oncancel}<button type="button" class="btn" onclick={oncancel}>Cancel</button>{/if}
    </form>
  {:else if !error}
    <p class="muted" aria-busy="true">Preparing the setup.</p>
  {/if}
  {#if error}<p class="error" role="alert">{error}</p>{/if}
</div>

<style>
  .tfa {
    display: flex;
    flex-direction: column;
    gap: 12px;
    font-size: 14px;
  }
  p {
    margin: 0;
  }
  .qr {
    align-self: flex-start;
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .secret code {
    overflow-wrap: anywhere;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 10px;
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
  .codes {
    display: grid;
    grid-template-columns: repeat(2, max-content);
    gap: 4px 24px;
    margin: 0;
    padding: 10px 14px;
    list-style: none;
    border: 1px solid var(--line);
    border-radius: 6px;
  }
  .muted {
    color: var(--muted);
  }
  .error {
    color: var(--alarm);
    font-size: 13.5px;
  }
</style>
