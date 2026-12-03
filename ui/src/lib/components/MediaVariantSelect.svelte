<script lang="ts">
  // Under a chosen library file that has variants: which version to use, the original (the
  // default) or one of its variants that is ready. The input keeps the path of the version, as it
  // always kept the path of a file. A few short versions are option buttons, more (or longer)
  // ones a select that is wide enough to read them. Draws nothing when there is nothing to choose.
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
  const options = $derived(choices.length <= 3 && choices.every((c) => c.label.length <= 26));
  const uid = $props.id();
</script>

{#if choices.length > 1}
  <div class="vs" data-testid="media-version">
    <span class="t-meta label" id="{uid}-l">Version</span>
    {#if options}
      <div class="seg" role="group" aria-labelledby="{uid}-l">
        {#each choices as c (c.item.id)}
          <button type="button" aria-pressed={c.item.path === path} {disabled} onclick={() => onchange(c.item)}>{c.label}</button>
        {/each}
      </div>
    {:else}
      <select
        class="field compact"
        aria-labelledby="{uid}-l"
        {disabled}
        value={path}
        onchange={(e) => {
          const next = choices.find((c) => c.item.path === e.currentTarget.value);
          if (next) onchange(next.item);
        }}
      >
        {#each choices as c (c.item.id)}<option value={c.item.path}>{c.label}</option>{/each}
      </select>
    {/if}
  </div>
{/if}

<style>
  .vs {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--s-2);
    min-width: 0;
  }
  .label {
    color: var(--ink-3);
    flex: none;
  }
  .seg {
    flex-wrap: wrap;
    max-width: 100%;
  }
  select {
    min-width: min(18rem, 100%);
    max-width: 100%;
  }
</style>
