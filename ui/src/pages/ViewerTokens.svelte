<script lang="ts">
  // Settings, Access: signed viewer tokens (docs/viewer-tokens.md). One click makes a signing key
  // (and with it a `signed` access backend); this block then shows the keys, rotates them, reveals
  // the secret for the middleware, signs a test token with play links and revokes a token id.
  // The server holds the keys; secrets never reach this page except in the one-time "Show secret"
  // answer (admins only).
  import { api, errorText } from '../lib/api';
  import type {
    SignedBackendInfo,
    SignedBackendWrite,
    SignedToken,
    SigningAlg,
    SigningKeyInfo,
    SigningKeySecret,
  } from '../lib/api-types';
  import { live } from '../lib/live.svelte';
  import { toasts } from '../lib/toast.svelte';
  import {
    algText,
    canRemoveKey,
    DEFAULT_OVERLAP,
    hasPublicKeys,
    jwksUrl,
    keyStateText,
    LIFETIMES,
    OVERLAPS,
    playLinks,
    unixText,
  } from '../lib/viewertokens';
  import AdvancedSection from '../lib/components/AdvancedSection.svelte';
  import ConfirmButton from '../lib/components/ConfirmButton.svelte';
  import CopyField from '../lib/components/CopyField.svelte';
  import EmptyState from '../lib/components/EmptyState.svelte';
  import Icon from '../lib/components/Icon.svelte';
  import Modal from '../lib/components/Modal.svelte';
  import PageHeader from '../lib/components/PageHeader.svelte';
  import '../lib/drawer.css';

  const uid = $props.id();
  const origin = window.location.origin;

  let backends = $state.raw<SignedBackendInfo[]>([]);
  let loaded = $state(false);
  let loadError = $state<string | null>(null);
  /** Something is being written; the actions wait for it. */
  let busy = $state(false);

  async function load() {
    try {
      backends = (await api.read<SignedBackendInfo[]>('/access/signed')).data;
      loadError = null;
    } catch (e) {
      loadError = errorText(e);
    } finally {
      loaded = true;
    }
  }

  // Loads once and again whenever the config changes (a key made elsewhere, the CLI, a reload).
  $effect(() => {
    void live.configChange.seq;
    void load();
  });

  /** The revision a config write goes with: the running one, read just before the write. */
  async function revision(): Promise<string> {
    return (await api.read<SignedBackendInfo[]>('/access/signed')).revision;
  }

  /** A write of the config (keys, revoke): `If-Match` with the current revision; replaces the backend it answers with. */
  async function write(method: 'POST' | 'DELETE', path: string, body: unknown, done: string): Promise<SignedBackendWrite | null> {
    if (busy) return null;
    busy = true;
    try {
      const reply = await api.change<SignedBackendWrite>(method, path, await revision(), body);
      toasts.show('ok', done);
      await load();
      return reply.data;
    } catch (e) {
      toasts.show('bad', errorText(e), 8000);
      return null;
    } finally {
      busy = false;
    }
  }

  // --- Create -------------------------------------------------------------------------------

  let createAlg = $state<SigningAlg>('hs256');
  let createUse = $state(true);

  async function create() {
    const body: Record<string, unknown> = { alg: createAlg, use_for_play: createUse };
    await write('POST', '/access/signed', body, 'Signing key created.');
  }

  // --- Show secret ----------------------------------------------------------------------------

  let secretOpen = $state(false);
  let secret = $state.raw<SigningKeySecret | null>(null);
  let secretError = $state<string | null>(null);

  async function reveal(b: SignedBackendInfo, k: SigningKeyInfo) {
    secret = null;
    secretError = null;
    secretOpen = true;
    try {
      secret = await api.post<SigningKeySecret>(`/access/signed/${encodeURIComponent(b.id)}/keys/${encodeURIComponent(k.kid)}/secret`, {});
    } catch (e) {
      secretError = errorText(e);
    }
  }

  // --- Remove a key ---------------------------------------------------------------------------

  async function removeKey(b: SignedBackendInfo, k: SigningKeyInfo) {
    await write('DELETE', `/access/signed/${encodeURIComponent(b.id)}/keys/${encodeURIComponent(k.kid)}`, undefined, `Key ${k.kid} removed.`);
  }

  // --- Rotate ---------------------------------------------------------------------------------

  let rotateOpen = $state(false);
  let rotateFor = $state<SignedBackendInfo | null>(null);
  let overlap = $state(DEFAULT_OVERLAP);
  let rotateAlg = $state<SigningAlg | ''>('');

  function startRotate(b: SignedBackendInfo) {
    rotateFor = b;
    overlap = DEFAULT_OVERLAP;
    rotateAlg = '';
    rotateOpen = true;
  }

  async function rotate() {
    if (!rotateFor) return;
    const seconds = OVERLAPS.find((o) => o.key === overlap)?.seconds ?? 86400;
    const body: Record<string, unknown> = { overlap_s: seconds };
    if (rotateAlg) body.alg = rotateAlg;
    const done = await write('POST', `/access/signed/${encodeURIComponent(rotateFor.id)}/keys`, body, 'Key rotated. Give the new key to the middleware.');
    if (done) rotateOpen = false;
  }

  // --- Sign a test token ----------------------------------------------------------------------

  let signOpen = $state(false);
  let signFor = $state<SignedBackendInfo | null>(null);
  let viewer = $state('');
  let signStream = $state('');
  let ttl = $state(3600);
  let maxStreams = $state('');
  let bindSession = $state(false);
  let signing = $state(false);
  let signError = $state<string | null>(null);
  let signed = $state.raw<{ token: SignedToken; stream: string } | null>(null);
  const links = $derived(signed ? playLinks(origin, signed.stream, signed.token.token) : []);

  function startSign(b: SignedBackendInfo) {
    signFor = b;
    viewer = 'test-viewer';
    signStream = '';
    ttl = 3600;
    maxStreams = '';
    bindSession = false;
    signError = null;
    signed = null;
    signOpen = true;
  }

  async function sign() {
    if (!signFor || signing) return;
    signing = true;
    signError = null;
    try {
      const body: Record<string, unknown> = { ttl_s: ttl };
      if (viewer.trim() !== '') body.viewer = viewer.trim();
      if (signStream !== '') body.streams = [signStream];
      const n = Number(maxStreams);
      if (maxStreams.trim() !== '' && Number.isInteger(n) && n > 0) body.max_streams = n;
      if (bindSession) body.bind_session = true;
      const token = await api.post<SignedToken>(`/access/signed/${encodeURIComponent(signFor.id)}/sign`, body);
      signed = { token, stream: signStream };
    } catch (e) {
      signError = errorText(e);
    } finally {
      signing = false;
    }
  }

  // --- Revoke ---------------------------------------------------------------------------------

  let revokeId = $state<Record<string, string>>({});

  async function revoke(b: SignedBackendInfo) {
    const jti = (revokeId[b.id] ?? '').trim();
    if (jti === '') return;
    const done = await write('POST', `/access/signed/${encodeURIComponent(b.id)}/revoke`, { jti }, `Token ${jti} revoked.`);
    if (done) revokeId = { ...revokeId, [b.id]: '' };
  }

  const dateText = (seconds?: number | null) => (seconds ? unixText(seconds) : '-');
  const tone = (s: string) => (s === 'signing' ? 'on' : s === 'retired' ? 'off' : s === 'retiring' ? 'warn' : '');
</script>

<PageHeader title="Viewer tokens" context="Signed play links: your website or middleware signs a short token, gammity checks it on every play and counts streams per viewer." />

{#if loadError}
  <p class="ld-err" role="alert">{loadError}</p>
{/if}

{#if loaded && backends.length === 0 && !loadError}
  <div class="empty">
    <EmptyState art="drm" title="No signing key yet." text="Viewer tokens let your website hand out play links without asking gammity. One click makes a key and turns it on." />
    <div class="create">
      <button type="button" class="btn primary" disabled={!live.canEditConfig || busy} onclick={() => void create()}>
        <Icon name="key" size={15} /> {busy ? 'Creating' : 'Create signing key'}
      </button>
      <p class="warn-line"><Icon name="warn" size={14} /> Afterwards every stream asks for a token, unless a stream sets its own access.</p>
      <AdvancedSection storageKey="viewer-tokens-create">
        {#snippet children()}
          <div class="ld-form">
            <div class="ld-field">
              <label class="ld-label" for="{uid}-alg">Algorithm</label>
              <select id="{uid}-alg" class="field" bind:value={createAlg}>
                <option value="hs256">HS256 (shared secret)</option>
                <option value="ed25519">Ed25519 (private key stays with the middleware)</option>
              </select>
              <p class="ld-hint">HS256 is the simplest. With Ed25519 gammity can check tokens with just the public key.</p>
            </div>
            <label class="ld-check">
              <input type="checkbox" bind:checked={createUse} />
              <span>Use it for all streams<small>Makes it the backend of the default playback access.</small></span>
            </label>
          </div>
        {/snippet}
      </AdvancedSection>
    </div>
  </div>
{/if}

{#each backends as b (b.id)}
  <section class="card" aria-label="Signed backend {b.id}">
    <header class="chead">
      <div>
        <h3><span class="mono">{b.id}</span></h3>
        <p class="used">
          {#if b.used_by.length > 0}Used by {b.used_by.map((u) => u).join(', ')}.{:else}Not used by any access policy yet. Name it in Playback access.{/if}
        </p>
      </div>
      <div class="acts">
        <button type="button" class="btn" disabled={!live.canEditConfig || busy} onclick={() => startRotate(b)}><Icon name="restart" size={15} /> Rotate key</button>
        <button type="button" class="btn" onclick={() => startSign(b)}><Icon name="play" size={15} /> Sign a test token</button>
      </div>
    </header>

    {#if b.problem}<p class="ld-err" role="alert">{b.problem}</p>{/if}

    <table class="kt" aria-label="Keys of {b.id}">
      <thead>
        <tr><th>Key</th><th>Algorithm</th><th>State</th><th>Created</th><th class="c-act"><span class="sr-only">Actions</span></th></tr>
      </thead>
      <tbody>
        {#each b.keys as k (k.kid)}
          <tr>
            <td class="mono">{k.kid}</td>
            <td>{algText(k.alg)}</td>
            <td><span class="pill {tone(k.state)}">{keyStateText(k)}</span></td>
            <td class="muted">{dateText(k.created)}</td>
            <td class="c-act">
              <div class="rl-acts">
                {#if k.can_sign}
                  <button type="button" class="rl-ibtn" title="Show secret" aria-label="Show secret of key {k.kid}" onclick={() => void reveal(b, k)}>
                    <Icon name="unlock" size={17} />
                  </button>
                {/if}
                {#if canRemoveKey(k, b.keys.length)}
                  <ConfirmButton
                    label="Remove"
                    ariaLabel="Remove key {k.kid}"
                    confirmText="Remove key {k.kid}?"
                    detail="Tokens it signed stop working at once. This cannot be undone."
                    actionLabel="Remove key"
                    danger
                    small
                    disabled={!live.canEditConfig || busy}
                    onconfirm={() => void removeKey(b, k)}
                  />
                {/if}
              </div>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>

    <div class="row2">
      <form
        class="revoke"
        onsubmit={(e) => (e.preventDefault(), void revoke(b))}
      >
        <label class="ld-label" for="{uid}-r-{b.id}">Revoke a token</label>
        <div class="ld-row">
          <input id="{uid}-r-{b.id}" class="field compact mono" autocomplete="off" spellcheck="false" placeholder="Token id (jti)" bind:value={revokeId[b.id]} />
          <button type="submit" class="btn" disabled={!live.canEditConfig || busy || (revokeId[b.id] ?? '').trim() === ''}>Revoke</button>
        </div>
        <p class="ld-hint">{b.revoked === 0 ? 'No token is revoked.' : `${b.revoked} token ${b.revoked === 1 ? 'id is' : 'ids are'} revoked.`} A revoked token is refused at once; running sessions end at their next re-check.</p>
      </form>

      {#if hasPublicKeys(b.keys)}
        <div class="jwks">
          <span class="ld-label">Public keys (JWKS)</span>
          <CopyField value={jwksUrl(origin, b.id)} label="JWKS address" what="JWKS address copied." />
          <p class="ld-hint">For another verifier. Ed25519 keys only; HS256 secrets are never listed.</p>
        </div>
      {/if}
    </div>
  </section>
{/each}

<Modal title={secret ? `Secret of key ${secret.kid}` : 'Secret'} bind:open={secretOpen}>
  <div class="ld-form">
    {#if secretError}
      <p class="ld-err" role="alert">{secretError}</p>
    {:else if !secret}
      <p class="ld-hint" aria-busy="true">Loading.</p>
    {:else if /^\$\{env:[A-Za-z_][A-Za-z0-9_]*\}$/.test(secret.secret)}
      <p class="ld-hint">This key is kept in the environment variable <code>{secret.secret.slice(6, -1)}</code> of the server. gammity does not show its value: take the key from wherever that variable is set.</p>
    {:else}
      <div class="ld-field">
        <span class="ld-label">{secret.alg === 'ed25519' ? 'Private key (32-byte seed, base64url)' : 'Shared secret'}</span>
        <CopyField value={secret.secret} label="secret" what="Secret copied." />
      </div>
      {#if secret.private_key_pem}
        <div class="ld-field">
          <span class="ld-label">Private key as PEM</span>
          <textarea class="field mono pem" readonly rows="5" aria-label="Private key as PEM" onfocus={(e) => e.currentTarget.select()}>{secret.private_key_pem}</textarea>
          <button type="button" class="btn small" onclick={async () => (await import('../lib/clipboard')).copyText(secret?.private_key_pem ?? '', 'PEM copied.')}><Icon name="copy" size={14} /> Copy PEM</button>
        </div>
      {/if}
      {#if secret.alg === 'ed25519'}
        {@const pub = backends.flatMap((b) => b.keys).find((k) => k.kid === secret?.kid)?.public_key}
        {#if pub}
          <div class="ld-field">
            <span class="ld-label">Public key</span>
            <CopyField value={pub} label="public key" what="Public key copied." />
          </div>
        {/if}
      {/if}
      <p class="ld-hint">Put it in your middleware, never in a web page or a repository. It stays on this server; showing it is logged.</p>
    {/if}
  </div>
  {#snippet footer()}
    <button type="button" class="btn primary" onclick={() => (secretOpen = false)}>Close</button>
  {/snippet}
</Modal>

<Modal title="Rotate key" bind:open={rotateOpen}>
  <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void rotate())}>
    <p class="plain">A new key signs from now on. The old keys keep checking tokens during the overlap, so links already handed out keep working.</p>
    <div class="ld-field">
      <label class="ld-label" for="{uid}-ov">Old keys keep working for</label>
      <select id="{uid}-ov" class="field" bind:value={overlap}>
        {#each OVERLAPS as o (o.key)}<option value={o.key}>{o.label}</option>{/each}
      </select>
      <p class="ld-hint">Pick at least the lifetime of the tokens you hand out.</p>
    </div>
    {#if overlap === 'now'}
      <p class="ld-err" role="alert">Every token signed with the old keys stops working at once. Use this when a key leaked.</p>
    {/if}
    <AdvancedSection storageKey="viewer-tokens-rotate">
      {#snippet children()}
        <div class="ld-field">
          <label class="ld-label" for="{uid}-ra">Algorithm of the new key</label>
          <select id="{uid}-ra" class="field" bind:value={rotateAlg}>
            <option value="">Same as the current key</option>
            <option value="hs256">HS256</option>
            <option value="ed25519">Ed25519</option>
          </select>
        </div>
      {/snippet}
    </AdvancedSection>
    <button type="submit" hidden aria-hidden="true" tabindex="-1">Rotate</button>
  </form>
  {#snippet footer()}
    <button type="button" class="btn ghost" onclick={() => (rotateOpen = false)}>Cancel</button>
    <button type="button" class="btn" class:primary={overlap !== 'now'} class:danger={overlap === 'now'} class:solid={overlap === 'now'} data-confirm-action disabled={busy} onclick={() => void rotate()}>
      {busy ? 'Rotating' : overlap === 'now' ? 'Rotate and retire old keys' : 'Rotate key'}
    </button>
  {/snippet}
</Modal>

<Modal title={signed ? 'Your test token' : 'Sign a test token'} bind:open={signOpen} wide>
  {#if signed}
    <div class="ld-form">
      <div class="ld-field">
        <span class="ld-label">Token</span>
        <CopyField value={signed.token.token} label="token" what="Token copied." />
        <p class="ld-hint">Signed with key <span class="mono">{signed.token.kid}</span>, valid until {unixText(signed.token.expires)}. Token id <span class="mono">{signed.token.jti}</span>.</p>
      </div>
      {#if links.length > 0}
        {#each links as l (l.label)}
          <div class="ld-field">
            <span class="ld-label">{l.label} link</span>
            <CopyField value={l.url} label="{l.label} link" what="Link copied." />
            {#if l.note}<p class="ld-hint">{l.note}</p>{/if}
          </div>
        {/each}
      {:else}
        <p class="ld-hint">The token opens every stream. Pick a stream to get ready play links.</p>
      {/if}
    </div>
  {:else}
    <form class="ld-form" onsubmit={(e) => (e.preventDefault(), void sign())}>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-v">Viewer</label>
        <input id="{uid}-v" class="field mono" autocomplete="off" spellcheck="false" bind:value={viewer} placeholder="user-42" />
        <p class="ld-hint">Who the token is for, for example a user id. Streams are counted per viewer.</p>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-s">Stream</label>
        <select id="{uid}-s" class="field" bind:value={signStream}>
          <option value="">All streams</option>
          {#each live.streams as s (s.id)}<option value={s.id}>{s.name === s.id ? s.id : `${s.name} (${s.id})`}</option>{/each}
        </select>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-t">Lifetime</label>
        <select id="{uid}-t" class="field" bind:value={ttl}>
          {#each LIFETIMES as l (l.seconds)}<option value={l.seconds}>{l.label}</option>{/each}
        </select>
      </div>
      <div class="ld-field">
        <label class="ld-label" for="{uid}-m">Most streams at once</label>
        <input id="{uid}-m" class="field" type="number" min="1" step="1" bind:value={maxStreams} placeholder="The backend's limit" />
      </div>
      <label class="ld-check">
        <input type="checkbox" bind:checked={bindSession} />
        <span>Bind to one session<small>The first player that uses the token keeps it; other devices are refused.</small></span>
      </label>
      {#if signError}<p class="ld-err" role="alert">{signError}</p>{/if}
      <button type="submit" hidden aria-hidden="true" tabindex="-1">Sign</button>
    </form>
  {/if}
  {#snippet footer()}
    {#if signed}
      <button type="button" class="btn primary" onclick={() => (signOpen = false)}>Done</button>
    {:else}
      <button type="button" class="btn ghost" onclick={() => (signOpen = false)}>Cancel</button>
      <button type="button" class="btn primary" disabled={signing} onclick={() => void sign()}>{signing ? 'Signing' : 'Sign token'}</button>
    {/if}
  {/snippet}
</Modal>

<style>
  .empty {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
  }
  .create {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--s-3);
    max-width: 520px;
  }
  .warn-line {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .card {
    border: 1px solid var(--line);
    border-radius: var(--r-dialog);
    background: var(--paper);
    padding: var(--s-4);
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    margin-bottom: var(--s-4);
  }
  .chead {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: var(--s-4);
    flex-wrap: wrap;
  }
  .chead h3 {
    margin: 0;
    font-size: var(--t-body);
  }
  .used {
    margin: 2px 0 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
  }
  .acts {
    display: flex;
    gap: var(--s-2);
    flex-wrap: wrap;
  }
  .kt {
    width: 100%;
    border-collapse: collapse;
  }
  .kt th {
    padding: 8px var(--s-3);
    text-align: left;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--ink-2);
    border-bottom: 1px solid var(--line);
  }
  .kt td {
    padding: 8px var(--s-3);
    border-bottom: 1px solid var(--line);
    font-size: var(--t-body);
    vertical-align: middle;
  }
  .kt tbody tr:last-child td {
    border-bottom: 0;
  }
  .c-act {
    width: 1%;
    white-space: nowrap;
    text-align: right;
  }
  .muted {
    color: var(--ink-2);
  }
  .pill {
    display: inline-block;
    border-radius: 999px;
    padding: 0 8px;
    font-size: var(--t-meta);
    line-height: 20px;
    background: var(--frame-bg);
    color: var(--ink-2);
    white-space: nowrap;
  }
  .pill.on {
    background: var(--navy-tint);
    color: var(--navy);
    font-weight: 500;
  }
  .pill.warn {
    color: var(--warn);
  }
  .row2 {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
    gap: var(--s-5);
  }
  .revoke,
  .jwks {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .pem {
    resize: vertical;
    font-size: var(--t-meta);
  }
  .plain {
    margin: 0;
  }
</style>
