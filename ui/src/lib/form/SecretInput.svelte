<script lang="ts">
  // A secret value. The server shows stored secrets as "***" and keeps them when that
  // placeholder is sent back, so an unchanged secret shows as dots and a "Change" button.
  // "Generate" asks the server for a new random value (nobody makes up a secret by hand): it is
  // shown once, with a copy button, and written when the form is saved.
  import { api, errorText } from '../api';
  import { copyText } from '../clipboard';
  import { wasMade } from './madesecrets';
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
  let made = $state(wasMade(value) ? (value ?? '') : '');
  const kept = $derived(value === KEPT && !changing);
  // A value made elsewhere in the form (a new hook endpoint) can arrive after the field was drawn.
  $effect(() => {
    if (made === '' && wasMade(value)) made = value ?? '';
  });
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
<div class="sx">
  {#if kept}
    <div class="box kept">
      <span class="dots" aria-hidden="true">••••••••</span>
      <span class="kt" id="{id}-kept">Stored<span class="more">. Kept unless you change it.</span></span>
      <span class="acts">
        <button type="button" class="tb" disabled={disabled || busy} aria-describedby="{id}-kept {id}-gen" onclick={() => void generate()}>Generate new</button>
        <button
          type="button"
          class="tb"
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
    <div class="box" class:invalid>
      <input
        {id}
        type={reveal ? 'text' : 'password'}
        autocomplete="off"
        spellcheck="false"
        placeholder="Type the value"
        title={'To keep it out of the config file, point to an environment variable instead: ${env:NAME}'}
        aria-describedby={describedby}
        aria-invalid={invalid}
        {disabled}
        bind:value
      />
      <button type="button" class="eye" onclick={() => (reveal = !reveal)} aria-pressed={reveal} aria-label={reveal ? "Hide value" : "Show value"} title={reveal ? 'Hide the value' : 'Show the value'}>
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          {#if reveal}
            <path d="M3 3l18 18M10.6 5.2A9.6 9.6 0 0 1 12 5c5 0 8.5 4.2 9.5 7a11 11 0 0 1-2.6 3.9M6.3 6.4A11 11 0 0 0 2.5 12c1 2.8 4.5 7 9.5 7 1.6 0 3-.4 4.2-1M9.9 9.9a3 3 0 0 0 4.2 4.2" />
          {:else}
            <path d="M2.5 12C3.5 9.2 7 5 12 5s8.5 4.2 9.5 7c-1 2.8-4.5 7-9.5 7s-8.5-4.2-9.5-7zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z" />
          {/if}
        </svg>
      </button>
      <button type="button" class="tb gen" class:primary={empty} disabled={disabled || busy} aria-describedby="{id}-gen" onclick={() => void generate()}>
        {busy ? 'Generating' : 'Generate'}
      </button>
    </div>
    {#if fresh}
      <p class="t-small fresh" role="status">
        Generated, shown this once: copy it now if you need it. Stored when you save.
        <button type="button" class="btn small ghost" onclick={() => void copyText(value ?? '', 'Secret copied.')}><Icon name="copy" size={14} /> Copy</button>
      </p>
    {/if}
  {/if}
</div>

<style>
  /* The width of the field decides how much the stored state says (a map row is narrow). */
  .sx {
    container-type: inline-size;
    min-width: 0;
    width: 100%;
  }
  /* One bordered control: the input, the eye and the "Generate" word inside it. */
  .box {
    display: flex;
    align-items: center;
    min-height: 36px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
    transition: border-color 120ms ease, box-shadow 120ms ease;
  }
  .box:has(input:focus-visible) {
    border-color: var(--navy);
    box-shadow: 0 0 0 3px var(--navy-tint);
  }
  .box.invalid {
    border-color: var(--alarm);
  }
  .box:has(input:disabled) {
    background: var(--frame-bg);
  }
  input {
    flex: 1;
    min-width: 0;
    align-self: stretch;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--ink);
    font: inherit;
    font-size: var(--t-body);
    padding: 5px 4px 5px 10px;
    border-radius: var(--r-control);
  }
  input::placeholder {
    color: var(--ink-3);
  }
  .eye {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    display: grid;
    place-items: center;
    flex: none;
    width: 30px;
    height: 30px;
    margin-right: 2px;
    border-radius: var(--r-control);
    color: var(--ink-3);
  }
  .eye:hover {
    color: var(--ink);
    background: var(--frame-bg);
  }
  .eye:focus-visible,
  .tb:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  /* A text button inside the control, set off by a hairline. */
  .tb {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    flex: none;
    align-self: stretch;
    display: inline-flex;
    align-items: center;
    padding: 0 10px;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
    white-space: nowrap;
    border-radius: var(--r-control);
  }
  .tb:hover:not(:disabled) {
    background: var(--navy-tint);
  }
  .tb:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .gen {
    border-left: 1px solid var(--line);
    border-radius: 0 calc(var(--r-control) - 1px) calc(var(--r-control) - 1px) 0;
  }
  .gen.primary {
    font-weight: 600;
    background: var(--navy-tint);
  }
  .kept {
    padding-left: 10px;
    background: var(--sunk);
    border-color: var(--line);
    gap: 8px;
  }
  .dots {
    letter-spacing: 1px;
    color: var(--ink-2);
    flex: none;
  }
  .kt {
    flex: 1;
    min-width: 0;
    font-size: var(--t-meta);
    color: var(--ink-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .acts {
    display: inline-flex;
    align-self: stretch;
    flex: none;
  }
  .acts .tb + .tb {
    border-left: 1px solid var(--line);
  }
  @container (max-width: 380px) {
    .more {
      display: none;
    }
  }
  @container (max-width: 270px) {
    .dots {
      display: none;
    }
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
