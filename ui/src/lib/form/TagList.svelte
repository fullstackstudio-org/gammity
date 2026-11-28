<script lang="ts">
  // A list of short values shown as chips: type a value and press Enter or comma to add it, or
  // pick one of the options. A searchable select with several values.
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
</script>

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
