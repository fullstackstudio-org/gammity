<script lang="ts">
  // A list of secrets, such as the revoked tokens. The server never shows the stored ones (they
  // arrive as "***") and keeps them as long as the list only grows. So adding a token is plain:
  // type it and it goes to the end. Removing a stored token cannot be done on its own: the
  // server cannot tell which of the others is which, so the remaining stored ones turn into
  // empty rows that need their value typed again (or a click on Remove if they should go too).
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
        <span class="field kept"><span class="dots" aria-hidden="true">•••••••</span> <span class="t-small">Stored</span></span>
      {:else}
        <input
          class="field grow"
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
      {/if}
      <button type="button" class="btn small" {disabled} aria-label="Remove {label} {i + 1}" onclick={() => removeAt(i)}>Remove</button>
    </div>
  {/each}
  <div class="row">
    <input
      {id}
      class="field grow"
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
    <button type="button" class="btn small" onclick={() => (reveal = !reveal)} aria-pressed={reveal}>{reveal ? 'Hide' : 'Show'}</button>
    <button type="button" class="btn small" disabled={disabled || draft.trim() === ''} onclick={add}>Add</button>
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
    gap: 6px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .grow {
    flex: 1;
    min-width: 0;
  }
  .kept {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 32px;
    background: var(--surface-2);
  }
  .dots {
    letter-spacing: 1px;
  }
  .empty,
  p {
    margin: 0;
  }
  .warn {
    color: var(--caution);
  }
</style>
