<script lang="ts">
  // The one disclosure per page, tab or drawer: everything that is not a key setting. It sits on
  // a tone step (not a box), opens with a 180 ms height animation, remembers open or closed per
  // `storageKey`, shows how many values differ from the default and, for a long list of fields,
  // a filter field whose text is passed to the content.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    title = 'More options',
    changed = 0,
    filterable = false,
    storageKey,
    open = $bindable(false),
    children,
  }: {
    title?: string;
    /** Number of values that differ from the default, shown in the header. */
    changed?: number;
    /** Show the filter field (use it when the section holds more than about twelve fields). */
    filterable?: boolean;
    /** Remembers open or closed in this browser under this key. */
    storageKey?: string;
    open?: boolean;
    /** Receives the filter text (empty when there is none). */
    children: Snippet<[string]>;
  } = $props();

  const uid = $props.id();
  let query = $state('');

  // Restore once, then keep writing; storage may be blocked, then the section simply starts closed.
  let restored = false;
  $effect.pre(() => {
    if (restored || !storageKey) return;
    restored = true;
    try {
      if (window.localStorage.getItem(`adv:${storageKey}`) === '1') open = true;
    } catch {
      /* storage not available */
    }
  });

  function toggle() {
    open = !open;
    if (!storageKey) return;
    try {
      window.localStorage.setItem(`adv:${storageKey}`, open ? '1' : '0');
    } catch {
      /* storage not available */
    }
  }
</script>

<section class="adv" class:open>
  <button type="button" class="head" aria-expanded={open} aria-controls="{uid}-body" onclick={toggle}>
    <span class="chev"><Icon name="chevron-down" size={16} /></span>
    <span class="t">{title}</span>
    {#if changed > 0}<span class="chg num">{changed} changed</span>{/if}
  </button>
  <div class="wrap" id="{uid}-body" inert={!open}>
    <div class="inner">
      <div class="content">
        {#if filterable}
          <input class="field compact filter" type="search" placeholder="Filter the settings" aria-label="Filter the advanced settings" bind:value={query} />
        {/if}
        {@render children(query.trim().toLowerCase())}
      </div>
    </div>
  </div>
</section>

<style>
  /* A quiet disclosure like "More options": no grey card around the settings. */
  .adv {
    overflow: hidden;
  }
  .head {
    all: unset;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    gap: var(--s-2);
    padding: 4px 0;
    cursor: pointer;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .head:hover .t {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .head:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: -2px;
  }
  .chev {
    display: grid;
    color: var(--ink-3);
    transition: transform 180ms var(--ease-out);
  }
  .open .chev {
    transform: rotate(180deg);
  }
  .chg {
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .wrap {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows 180ms var(--ease-out);
  }
  .open .wrap {
    grid-template-rows: 1fr;
  }
  .inner {
    overflow: hidden;
    min-height: 0;
  }
  .content {
    display: flex;
    flex-direction: column;
    gap: var(--s-4);
    padding: var(--s-4) 0 4px;
  }
  .filter {
    max-width: 320px;
  }
  @media (prefers-reduced-motion: reduce) {
    .wrap {
      transition: none;
    }
  }
</style>
