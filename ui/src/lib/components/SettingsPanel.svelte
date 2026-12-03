<script lang="ts">
  // A group of settings on an entity page: a heading, an optional line that says what the group
  // does, and the fields. Settings sit in panels like this one so the live state above them (a
  // compact strip of numbers) and the settings below are told apart by shape and by heading.
  //
  // Inside a form section (form/FormSection.svelte) the section already gives the title and the
  // sentence: the panel then draws no box and no heading of its own, only its intro and fields.
  import { getContext, type Snippet } from 'svelte';
  import { FORM_SECTION } from '../form/section';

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

  const uid = $props.id();
  const inSection = getContext<boolean | undefined>(FORM_SECTION) === true;
</script>

{#if inSection}
  <div class="flat">
    {#if aside}<span class="aside flat-aside">{@render aside()}</span>{/if}
    {#if intro}<p class="intro">{intro}</p>{/if}
    {@render children()}
  </div>
{:else}
<section class="panel sp" aria-labelledby="{uid}-h">
  <header class="panel-head">
    <h2 id="{uid}-h">{title}</h2>
    {#if aside}<span class="aside">{@render aside()}</span>{/if}
  </header>
  <div class="body">
    {#if intro}<p class="intro">{intro}</p>{/if}
    {@render children()}
  </div>
</section>
{/if}

<style>
  h2 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  .aside {
    margin-left: auto;
    font-weight: 400;
    font-size: 13px;
    color: var(--muted);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 16px;
    padding: 16px 18px 18px;
  }
  .flat {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    min-width: 0;
  }
  .flat-aside {
    margin-left: 0;
  }
  .intro {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
</style>
