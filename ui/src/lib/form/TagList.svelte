<script lang="ts">
  // A list of short values. With values to pick from it is a searchable select with several
  // values (chips). Without any (free text, such as mirror URLs) it is a plain list: one row per
  // entry with a remove button, and an input at the end to add the next one (Enter or the Add
  // button). No select-like box with a chevron for something you only type.
  import Icon from '../components/Icon.svelte';
  import SearchableSelect, { type Choice } from './SearchableSelect.svelte';

  let {
    items = $bindable(),
    id,
    label,
    options = [],
    free = true,
    numeric = false,
    placeholder = 'Add a value',
    invalid = false,
    describedby,
    disabled = false,
  }: {
    items: (string | number)[] | undefined;
    id: string;
    label: string;
    /** Values to pick from. */
    options?: Choice[];
    /** Text that is not an option can be added too. */
    free?: boolean;
    /** Whole numbers are stored as numbers. */
    numeric?: boolean;
    placeholder?: string;
    invalid?: boolean;
    describedby?: string;
    disabled?: boolean;
  } = $props();

  const parse = (text: string): string | number => (numeric && /^\d+$/.test(text) ? Number(text) : text);

  const plainList = $derived(options.length === 0 && free);
  const list = $derived(items ?? []);
  let draft = $state('');

  function add() {
    const v = draft.trim();
    if (v === '') return;
    items = [...list, parse(v)];
    draft = '';
  }
  function edit(i: number, text: string) {
    const next = [...list];
    next[i] = parse(text);
    items = next;
  }
  function removeAt(i: number) {
    items = list.filter((_, n) => n !== i);
  }
</script>

{#if plainList}
  <div class="pl" role="group" aria-label={label}>
    {#each list as value, i (i)}
      <div class="row">
        <input class="field mono" type="text" autocomplete="off" spellcheck="false" aria-label="Entry {i + 1} of {label}" value={String(value)} {disabled} oninput={(e) => edit(i, e.currentTarget.value)} />
        <button type="button" class="ib" {disabled} aria-label="Remove entry {i + 1} of {label}" title="Remove" onclick={() => removeAt(i)}>
          <Icon name="close" size={16} />
        </button>
      </div>
    {/each}
    <div class="row">
      <input
        {id}
        class="field mono"
        type="text"
        autocomplete="off"
        spellcheck="false"
        aria-label={label}
        aria-describedby={describedby}
        aria-invalid={invalid}
        {placeholder}
        {disabled}
        bind:value={draft}
        onkeydown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            add();
          }
        }}
      />
      <button type="button" class="btn small add" disabled={disabled || draft.trim() === ''} onclick={add}>
        <Icon name="plus" size={14} /> Add
      </button>
    </div>
  </div>
{:else}
  <SearchableSelect
    {id}
    {label}
    {options}
    bind:values={() => (items ?? []).map(String), (v) => (items = (v ?? []).map(parse))}
    multiple
    creatable={free}
    {placeholder}
    {invalid}
    {describedby}
    {disabled}
    mono
  />
{/if}

<style>
  .pl {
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
  .row .field {
    flex: 1;
    min-width: 0;
  }
  .add {
    flex: none;
    margin-left: var(--s-1);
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
</style>
