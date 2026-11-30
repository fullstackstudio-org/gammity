<script lang="ts">
  // The key fields of an object (3 to 6), in a grid of two or three columns on a tone step, with
  // the save buttons in the corner of the same block. Everything else goes in an AdvancedSection.
  import type { Snippet } from 'svelte';

  let {
    title,
    columns = 3,
    children,
    actions,
  }: {
    title?: string;
    columns?: 2 | 3;
    children: Snippet;
    /** Usually <SaveButtons>; it sits at the end of the block. */
    actions?: Snippet;
  } = $props();
</script>

<section class="key sunk" aria-label={title}>
  {#if title}<h2>{title}</h2>{/if}
  <div class="grid" style:--cols={columns}>{@render children()}</div>
  {#if actions}<div class="act">{@render actions()}</div>{/if}
</section>

<style>
  .key {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(var(--cols), minmax(0, 1fr));
    gap: var(--s-4) var(--s-5);
    align-items: start;
  }
  .act {
    display: flex;
    justify-content: flex-end;
  }
  @media (max-width: 900px) {
    .grid {
      grid-template-columns: repeat(min(var(--cols), 2), minmax(0, 1fr));
    }
  }
  @media (max-width: 560px) {
    .grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
