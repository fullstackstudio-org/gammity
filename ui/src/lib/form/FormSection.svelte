<script lang="ts">
  // One group of settings on a settings screen (docs/dashboard.md, "Form sections"): a title, one
  // sentence that says what the group controls, then its fields and, at the end, the group's own
  // "More options". Sections are separated by space and a hairline, never by a box. When the
  // section is wide enough (a page, not a drawer) the title and explanation sit in a left column
  // of about a third and the fields on the right; narrower, they stack.
  //
  // Fields inside use the section style (help line always shown, unit suffix, plain labels from
  // form/labels.ts): see form/section.ts. Put the fields in a `.fs-grid` (and `.fs-wide` for a
  // field that takes the whole row).
  import { setContext, type Snippet } from 'svelte';
  import MoreOptions from './MoreOptions.svelte';
  import { FORM_SECTION } from './section';

  let {
    title,
    intro,
    aside,
    children,
    more,
    moreChanged = 0,
    moreProblems = 0,
    moreKey,
    moreLabel,
    moreOpen = $bindable(false),
  }: {
    title: string;
    /** One sentence: what this group controls, in the operator's words. */
    intro?: string | Snippet;
    /** Small content under the explanation (a status, a link). */
    aside?: Snippet;
    children: Snippet;
    /** The settings of this group that most people never change. */
    more?: Snippet;
    moreChanged?: number;
    moreProblems?: number;
    /** Remembers the "More options" disclosure open or closed in this browser. */
    moreKey?: string;
    moreLabel?: string;
    /** Whether "More options" is open (bind it to build costly content only when shown). */
    moreOpen?: boolean;
  } = $props();

  setContext(FORM_SECTION, true);
  const uid = $props.id();
</script>

<section class="fsec" aria-labelledby="{uid}-t">
  <div class="fsec-grid">
    <div class="fsec-head">
      <h3 id="{uid}-t">{title}</h3>
      {#if typeof intro === 'string'}<p class="fsec-intro">{intro}</p>{:else if intro}<div class="fsec-intro">{@render intro()}</div>{/if}
      {#if aside}<div class="fsec-aside">{@render aside()}</div>{/if}
    </div>
    <div class="fsec-body">
      {@render children()}
      {#if more}
        <MoreOptions label={moreLabel} changed={moreChanged} problems={moreProblems} storageKey={moreKey} bind:open={moreOpen}>
          {@render more()}
        </MoreOptions>
      {/if}
    </div>
  </div>
</section>

<style>
  .fsec {
    container-type: inline-size;
    padding: var(--fs-space) 0;
    border-top: 1px solid var(--line);
  }
  /* The first section of a list starts right under the tab, without a line. */
  :global(.fs-list) > .fsec:first-child {
    border-top: 0;
    padding-top: var(--s-2);
  }
  .fsec-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--s-4);
  }
  @container (min-width: 860px) {
    .fsec-grid {
      grid-template-columns: minmax(0, 1fr) minmax(0, 2fr);
      gap: var(--s-6) var(--s-7);
    }
    /* Beside a long list of fields the title and its sentence stay in view while it scrolls. A page
       with a sticky header of its own sets --fs-sticky-top to the height of that header. */
    .fsec-head {
      position: sticky;
      top: var(--fs-sticky-top, var(--s-5));
      align-self: start;
    }
  }
  .fsec-head {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  h3 {
    margin: 0;
    font-size: var(--t-section);
    line-height: 22px;
    font-weight: 600;
    color: var(--ink);
  }
  .fsec-intro {
    margin: 0;
    max-width: 44ch;
    font-size: var(--t-body);
    line-height: 21px;
    color: var(--ink-2);
  }
  .fsec-intro :global(p) {
    margin: 0;
  }
  .fsec-aside {
    margin-top: var(--s-1);
    font-size: var(--t-meta);
    color: var(--ink-3);
  }
  .fsec-body {
    display: flex;
    flex-direction: column;
    gap: var(--s-5);
    min-width: 0;
  }
</style>
