<script lang="ts">
  // A list of secrets, such as the revoked tokens. The server never shows the stored ones (they
  // arrive as "***") and keeps them as long as the list only grows. So adding a token is plain:
  // type it and it goes to the end. Removing a stored token cannot be done on its own: the
  // server cannot tell which of the others is which, so the remaining stored ones turn into
  // empty rows that need their value typed again (or a click on Remove if they should go too).
  import Icon from '../components/Icon.svelte';

  let {
    items = $bindable(),
    id,
    label,
    disabled = false,
    invalid = false,
    describedby,
  }: {
    items: string[] | undefined;
    id: string;
    label: string;
    disabled?: boolean;
    invalid?: boolean;
    describedby?: string;
  } = $props();

  const KEPT = '***';
  const list = $derived(items ?? []);
  const pending = $derived(list.filter((v) => v === '').length);
  let draft = $state('');
  let reveal = $state(false);

  function set(i: number, v: string) {
    const next = [...list];
    next[i] = v;
    items = next;
  }

  function removeAt(i: number) {
    const wasStored = list[i] === KEPT;
    // Whatever is stored after this point can no longer be matched by position.
    const next = list.filter((_, n) => n !== i).map((v) => (wasStored && v === KEPT ? '' : v));
    items = next;
  }

  function add() {
    const v = draft.trim();
    if (v === '') return;
    items = [...list, v];
    draft = '';
  }
</script>

<div class="sl" role="group" aria-label={label}>
  {#if list.length === 0}
    <p class="empty t-small">None yet.</p>
  {/if}
  {#each list as value, i (i)}
    <div class="row">
      {#if value === KEPT}
        <span class="box kept"><span class="dots" aria-hidden="true">••••••••</span> <span class="t-small">Stored</span></span>
      {:else}
        <span class="box" class:invalid={value === '' || invalid}>
          <input
            type={reveal ? 'text' : 'password'}
            autocomplete="off"
            spellcheck="false"
            aria-label="{label} {i + 1}"
            placeholder={value === '' ? 'Type this token again, or remove the row' : ''}
            aria-invalid={value === '' || invalid}
            {disabled}
            {value}
            oninput={(e) => set(i, e.currentTarget.value)}
          />
        </span>
      {/if}
      <button type="button" class="ib" {disabled} aria-label="Remove {label} {i + 1}" title="Remove" onclick={() => removeAt(i)}>
        <Icon name="close" size={16} />
      </button>
    </div>
  {/each}
  <div class="row">
    <span class="box" class:invalid>
      <input
        {id}
        type={reveal ? 'text' : 'password'}
        autocomplete="off"
        spellcheck="false"
        placeholder="Add a token"
        aria-describedby={describedby}
        aria-invalid={invalid}
        {disabled}
        bind:value={draft}
        onkeydown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            add();
          }
        }}
      />
      <button type="button" class="tb" onclick={() => (reveal = !reveal)} aria-pressed={reveal}>{reveal ? 'Hide' : 'Show'}</button>
      <button type="button" class="tb add" disabled={disabled || draft.trim() === ''} onclick={add}>Add</button>
    </span>
  </div>
  {#if pending > 0}
    <p class="t-small warn" role="status">
      {pending} stored {pending === 1 ? 'token needs' : 'tokens need'} typing again: after a removal gammity cannot tell which stored token is which.
    </p>
  {:else if list.some((v) => v === KEPT)}
    <p class="t-small">Stored tokens stay as they are. New ones are added after them. To remove a stored token you type the ones you keep again.</p>
  {/if}
</div>

<style>
  .sl {
    display: flex;
    flex-direction: column;
    gap: var(--s-2);
    min-width: 0;
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--s-1);
    min-width: 0;
  }
  .box {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    min-height: 36px;
    border: 1px solid var(--line-strong);
    border-radius: var(--r-control);
    background: var(--paper);
  }
  .box:has(input:focus-visible) {
    border-color: var(--navy);
    box-shadow: 0 0 0 3px var(--navy-tint);
  }
  .box.invalid {
    border-color: var(--alarm);
  }
  .box.kept {
    gap: 8px;
    padding: 0 10px;
    background: var(--sunk);
    border-color: var(--line);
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
  }
  input::placeholder {
    color: var(--ink-3);
  }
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
  }
  .tb:hover:not(:disabled) {
    background: var(--navy-tint);
  }
  .tb:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .tb:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .add {
    border-left: 1px solid var(--line);
    border-radius: 0 calc(var(--r-control) - 1px) calc(var(--r-control) - 1px) 0;
  }
  .ib {
    all: unset;
    box-sizing: border-box;
    cursor: pointer;
    flex: none;
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border-radius: var(--r-control);
    color: var(--ink-3);
  }
  .ib:hover:not(:disabled) {
    background: var(--alarm-tint);
    color: var(--alarm);
  }
  .ib:focus-visible {
    outline: 2px solid var(--navy);
  }
  .ib:disabled {
    opacity: 0.35;
    cursor: default;
  }
  .dots {
    letter-spacing: 1px;
    color: var(--ink-2);
  }
  .empty,
  p {
    margin: 0;
  }
  .warn {
    color: var(--warn);
  }
</style>
