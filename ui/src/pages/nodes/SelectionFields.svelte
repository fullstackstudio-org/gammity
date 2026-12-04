<script lang="ts">
  // Three lists that name channels: by id, by category and by tag. Used for the channels an upstream
  // gives by itself, what is left out of that, and the channels a downstream may see.
  import type { Choice } from '../../lib/form/SearchableSelect.svelte';
  import TagList from '../../lib/form/TagList.svelte';
  import type { Selection } from '../../lib/nodepage';
  import '../../lib/drawer.css';

  let {
    value = $bindable(),
    label,
    idOptions = [],
    categoryOptions = [],
    tagOptions = [],
    idPlaceholder = 'npo1',
    disabled = false,
  }: {
    value: Selection;
    /** What the lists are for ("Channels to take"), for the accessible names. */
    label: string;
    idOptions?: Choice[];
    categoryOptions?: Choice[];
    tagOptions?: Choice[];
    idPlaceholder?: string;
    disabled?: boolean;
  } = $props();

  const uid = $props.id();
  const text = (v: (string | number)[] | undefined): string[] => (v ?? []).map(String);
</script>

<div class="np-sel">
  <div class="ld-field">
    <label class="ld-label" for="{uid}-ids">Channel ids</label>
    <TagList bind:items={() => value.ids, (v) => (value = { ...value, ids: text(v) })} id="{uid}-ids" label="{label}: channel ids" options={idOptions} placeholder={idPlaceholder} {disabled} />
  </div>
  <div class="ld-field">
    <label class="ld-label" for="{uid}-cat">Categories</label>
    <TagList bind:items={() => value.categories, (v) => (value = { ...value, categories: text(v) })} id="{uid}-cat" label="{label}: categories" options={categoryOptions} placeholder="news" {disabled} />
  </div>
  <div class="ld-field">
    <label class="ld-label" for="{uid}-tag">Tags</label>
    <TagList bind:items={() => value.tags, (v) => (value = { ...value, tags: text(v) })} id="{uid}-tag" label="{label}: tags" options={tagOptions} placeholder="hd" {disabled} />
  </div>
</div>
