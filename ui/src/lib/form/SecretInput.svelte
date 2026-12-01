<script lang="ts">
  // A secret value. The server shows stored secrets as "***" and keeps them when that
  // placeholder is sent back, so an unchanged secret shows as dots and a "Change" button.
  // "Generate" asks the server for a new random value (nobody makes up a secret by hand): it is
  // shown once, with a copy button, and written when the form is saved.
  import { api, errorText } from '../api';
  import { copyText } from '../clipboard';
  import { toasts } from '../toast.svelte';
  import Icon from '../components/Icon.svelte';

  let {
    value = $bindable(),
    id,
    label,
    invalid = false,
    describedby,
    disabled = false,
    format = 'token',
  }: {
    value: string | undefined;
    id: string;
    label: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
    /** What the server makes: a long `token` (default) or a short hex code. */
    format?: 'token' | 'hex16' | 'hex8' | 'hex6';
  } = $props();

  const KEPT = '***';
  let changing = $state(false);
  let reveal = $state(false);
  let busy = $state(false);
  /** The value this field made, while it is still the value of the field. */
  let made = $state('');
  const kept = $derived(value === KEPT && !changing);
  const fresh = $derived(made !== '' && value === made);
  const empty = $derived((value ?? '') === '');

  async function generate() {
    busy = true;
    try {
      const reply = await api.post<{ secret: string }>('/secrets/generate', { format });
      changing = true;
      made = reply.secret;
      value = reply.secret;
      reveal = true;
    } catch (e) {
      toasts.show('bad', `Could not generate a secret: ${errorText(e)}`);
    } finally {
      busy = false;
    }
  }
</script>

<span class="sr-only" id="{id}-gen">Makes a new random value for {label}</span>
{#if kept}
  <div class="kept field">
    <span class="dots" aria-hidden="true">•••••••</span>
    <span class="t-small" id="{id}-kept">Stored. Kept unless you change it.</span>
    <span class="acts">
      <button type="button" class="btn small" disabled={disabled || busy} aria-describedby="{id}-kept {id}-gen" onclick={() => void generate()}>Generate new</button>
      <button
        type="button"
        class="btn small"
        {disabled}
        onclick={() => {
          changing = true;
          value = '';
        }}
        aria-describedby="{id}-kept"
        aria-label="Change {label}">Change</button
      >
    </span>
  </div>
{:else}
  <div class="row">
    <input
      {id}
      class="field grow"
      type={reveal ? 'text' : 'password'}
      autocomplete="off"
      spellcheck="false"
      placeholder={'Value or ${env:NAME}'}
      aria-describedby={describedby}
      aria-invalid={invalid}
      {disabled}
      bind:value
    />
    <button type="button" class="btn small" onclick={() => (reveal = !reveal)} aria-pressed={reveal}>{reveal ? 'Hide' : 'Show'}</button>
    <button type="button" class="btn small" class:primary={empty} disabled={disabled || busy} aria-describedby="{id}-gen" onclick={() => void generate()}>
      <Icon name="key" size={14} /> {busy ? 'Generating' : 'Generate'}
    </button>
  </div>
  {#if fresh}
    <p class="t-small fresh" role="status">
      Generated. It is shown this once: copy it now if something else needs it. It is stored when you save.
      <button type="button" class="btn small ghost" onclick={() => void copyText(value ?? '', 'Secret copied.')}><Icon name="copy" size={14} /> Copy</button>
    </p>
  {/if}
{/if}

<style>
  .kept,
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .kept {
    min-height: 32px;
    padding: 2px 8px 2px 10px;
    background: var(--sunk);
  }
  .dots {
    letter-spacing: 1px;
    font-size: var(--t-body);
  }
  .acts {
    margin-left: auto;
    display: inline-flex;
    gap: 6px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .fresh {
    margin: 6px 0 0;
    color: var(--ink-2);
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
</style>
