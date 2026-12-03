<script lang="ts">
  // A group of settings on an entity page: a heading, an optional line that says what the group
  // does, and the fields, drawn as a form section (form/FormSection.svelte).
  //
  // Inside a form section (form/FormSection.svelte) the section already gives the title and the
  // sentence: the panel then draws no box and no heading of its own, only its intro and fields.
  import { getContext, type Snippet } from 'svelte';
  import { FORM_SECTION } from '../form/section';
  import FormSection from '../form/FormSection.svelte';

  let {
    title,
    intro,
    aside,
    children,
  }: {
    title: string;
    intro?: string;
    /** Small content on the right of the heading. */
    aside?: Snippet;
    children: Snippet;
  } = $props();

  const inSection = getContext<boolean | undefined>(FORM_SECTION) === true;
</script>

{#if inSection}
  <div class="flat">
    {#if aside}<span class="aside">{@render aside()}</span>{/if}
    {#if intro}<p class="intro">{intro}</p>{/if}
    {@render children()}
  </div>
{:else}
  <FormSection {title} {intro} {aside}>
    {@render children()}
  </FormSection>
{/if}

<style>
  .flat {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .aside {
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .intro {
    margin: 0;
    color: var(--ink-2);
    font-size: var(--t-meta);
  }
</style>
