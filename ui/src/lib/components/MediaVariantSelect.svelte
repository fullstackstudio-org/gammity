<script lang="ts">
  // Under a chosen library file that has variants: which version to use, the original (the
  // default) or one of its variants that is ready. The input keeps the path of the version, as it
  // always kept the path of a file. Draws nothing when there is nothing to choose.
  import type { MediaItem } from '../media';
  import { media } from '../media.svelte';
  import { versionChoices } from '../mediavariants';

  let {
    path,
    disabled = false,
    onchange,
  }: {
    /** The path of the chosen file: the original or one of its variants. */
    path: string;
    disabled?: boolean;
    /** The version that was chosen; the caller saves its path. */
    onchange: (file: MediaItem) => void;
  } = $props();

  const choices = $derived(versionChoices(media.items, path));
  const uid = $props.id();
</script>

{#if choices.length > 1}
  <div class="vs" data-testid="media-version">
    <label class="t-meta" for="{uid}-v">Version</label>
    <select
      id="{uid}-v"
      class="field compact"
      {disabled}
      value={path}
      onchange={(e) => {
        const next = choices.find((c) => c.item.path === e.currentTarget.value);
        if (next) onchange(next.item);
      }}
    >
      {#each choices as c (c.item.id)}<option value={c.item.path}>{c.label}</option>{/each}
    </select>
  </div>
{/if}

<style>
  .vs {
    display: flex;
    align-items: center;
    gap: var(--s-2);
    min-width: 0;
  }
  .vs label {
    color: var(--ink-3);
    flex: none;
  }
  .vs select {
    min-width: 0;
    max-width: 100%;
  }
</style>
