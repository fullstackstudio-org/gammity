<script lang="ts">
  // The key of a peer or an upstream, write-only: a stored key is never shown (only the
  // placeholder the server sends), a new one is made by the server ("Generate key", POST
  // /secrets/generate) and shown once, or typed (a pasted key, or an environment reference).
  // The drawer writes it to the config through the review dialog.
  import { api, errorText } from '../../lib/api';
  import CopyField from '../../lib/components/CopyField.svelte';
  import Icon from '../../lib/components/Icon.svelte';
  import { REDACTED } from '../../lib/link';
  import { toasts } from '../../lib/toast.svelte';

  let {
    id,
    value = $bindable(),
    generated = $bindable(false),
    existing = false,
    label = 'Key',
    invalid = false,
    describedby,
    disabled = false,
    note,
  }: {
    id: string;
    /** The key to write: the placeholder while a stored key is kept. */
    value: string;
    /** The key was made here (it is shown once, and the hand-over offers it). */
    generated?: boolean;
    /** The entry has a stored key. */
    existing?: boolean;
    label?: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
    /** What the key is for, under the buttons. */
    note?: string;
  } = $props();

  let typing = $state(false);
  const kept = $derived(existing && value === REDACTED && !typing);

  let busy = $state(false);

  async function make() {
    busy = true;
    try {
      const reply = await api.post<{ secret: string }>('/secrets/generate', { format: 'token' });
      value = reply.secret;
      generated = true;
      typing = false;
    } catch (e) {
      toasts.show('bad', `Could not generate a key: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }

  function type() {
    typing = true;
    generated = false;
    if (value === REDACTED) value = '';
  }

  function keep() {
    typing = false;
    generated = false;
    value = REDACTED;
  }
</script>

<div class="kf">
  <span class="ld-label" id="{id}-l">{label}</span>
  {#if kept}
    <div class="ld-row">
      <span class="stored" id={id}><Icon name="lock" size={14} /> Stored, not shown</span>
      <button type="button" class="btn small" disabled={disabled || busy} onclick={() => void make()}><Icon name="key" size={14} /> Generate new key</button>
      <button type="button" class="btn small ghost" {disabled} onclick={type}>Enter a key</button>
    </div>
  {:else if generated}
    <div class="ld-keybox">
      <CopyField value={value} label="New key" what="Key copied." />
      <p class="ld-hint">Shown once. Copy it now: after saving, the hand-over for the other server shows it one last time, and the stored key is never shown again.</p>
      <div class="ld-row">
        <button type="button" class="btn small" disabled={disabled || busy} onclick={() => void make()}>Generate another</button>
        {#if existing}<button type="button" class="btn small ghost" {disabled} onclick={keep}>Keep the stored key</button>{/if}
      </div>
    </div>
  {:else if typing || !existing}
    <input
      {id}
      class="field mono"
      type="password"
      autocomplete="off"
      spellcheck="false"
      aria-labelledby="{id}-l"
      aria-invalid={invalid}
      aria-describedby={describedby}
      placeholder="Paste the key, or an environment reference"
      {disabled}
      bind:value
    />
    <div class="ld-row">
      <button type="button" class="btn small" class:primary={value === ''} disabled={disabled || busy} onclick={() => void make()}><Icon name="key" size={14} /> Generate key</button>
      {#if existing}<button type="button" class="btn small ghost" {disabled} onclick={keep}>Keep the stored key</button>{/if}
    </div>
  {/if}
  {#if note}<p class="ld-hint">{note}</p>{/if}
</div>

<style>
  .kf {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
  }
  .stored {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--ink-2);
    font-size: var(--t-body);
  }
</style>
