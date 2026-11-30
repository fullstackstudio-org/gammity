<script lang="ts">
  // Free text with suggestions from a live source (EPG channel ids, categories, tags, multicast
  // addresses, network interfaces). What is typed is the value; the suggestions only help. Built
  // on SearchableSelect in its free-text mode; the source is asked when the list opens and again,
  // debounced, as the person types. An answer to an older question is dropped.
  import SearchableSelect, { type Choice } from './SearchableSelect.svelte';

  let {
    id,
    label,
    value = $bindable(),
    source,
    placeholder = 'Type or pick',
    mono = false,
    disabled = false,
    invalid = false,
    describedby,
    debounceMs = 150,
    onchange,
  }: {
    id: string;
    label?: string;
    value?: string | undefined;
    /** The suggestions for the text typed so far ('' when the list opens). */
    source: (query: string) => Promise<Choice[]> | Choice[];
    placeholder?: string;
    mono?: boolean;
    disabled?: boolean;
    invalid?: boolean;
    describedby?: string;
    debounceMs?: number;
    onchange?: (value: string | undefined) => void;
  } = $props();

  let options = $state<Choice[]>([]);
  let loading = $state(false);
  let asked = 0;
  let timer: number | undefined;

  async function load(query: string) {
    const mine = ++asked;
    loading = true;
    try {
      const got = await source(query);
      if (mine === asked) options = got;
    } catch {
      if (mine === asked) options = [];
    } finally {
      if (mine === asked) loading = false;
    }
  }

  function typed(query: string) {
    window.clearTimeout(timer);
    timer = window.setTimeout(() => void load(query), debounceMs);
  }

  $effect(() => () => window.clearTimeout(timer));
</script>

<SearchableSelect
  {id}
  {label}
  {options}
  {loading}
  bind:value
  free
  {placeholder}
  {mono}
  {disabled}
  {invalid}
  {describedby}
  {onchange}
  onopen={() => void load(value ?? '')}
  onquery={typed}
/>
