<script lang="ts">
  // The quiet "More options" disclosure at the end of a form section: the settings of that group
  // that most people never change. Closed by default, it says how many of them are set; it opens
  // by itself when one of them has a problem. The content stays in the page while closed (inert),
  // so "Go to field" and the tests still find every setting. Remembers open or closed per
  // `storageKey` in this browser.
  import type { Snippet } from 'svelte';
  import Icon from '../components/Icon.svelte';

  let {
    label = 'More options',
    changed = 0,
    problems = 0,
    storageKey,
    open = $bindable(false),
    children,
  }: {
    label?: string;
    /** Settings inside that hold a value (other than the default). */
    changed?: number;
    /** Problems found inside: the disclosure opens. */
    problems?: number;
    storageKey?: string;
    open?: boolean;
    children: Snippet;
  } = $props();

  const uid = $props.id();

  let restored = false;
  $effect.pre(() => {
    if (restored || !storageKey) return;
    restored = true;
    try {
      if (window.localStorage.getItem(`more:${storageKey}`) === '1') open = true;
    } catch {
      /* storage not available */
    }
  });
  $effect.pre(() => {
    if (problems > 0) open = true;
  });

  function toggle() {
    open = !open;
    if (!storageKey) return;
    try {
      window.localStorage.setItem(`more:${storageKey}`, open ? '1' : '0');
    } catch {
      /* storage not available */
    }
  }
</script>

<div class="mo" class:open>
  <button type="button" class="head" aria-expanded={open} aria-controls="{uid}-b" onclick={toggle}>
    <span class="chev" aria-hidden="true"><Icon name="chevron-down" size={14} /></span>
    {label}
    {#if changed > 0 && !open}<span class="n num">{changed} set</span>{/if}
  </button>
  <div class="wrap" id="{uid}-b" inert={!open}>
    <div class="inner">
      <div class="content">{@render children()}</div>
    </div>
  </div>
</div>

<style>
  .head {
    all: unset;
    box-sizing: border-box;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 0;
    cursor: pointer;
    font-size: var(--t-meta);
    font-weight: 500;
    color: var(--navy);
  }
  .head:hover {
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .head:focus-visible {
    outline: 2px solid var(--navy);
    outline-offset: 2px;
    border-radius: 3px;
  }
  .chev {
    display: grid;
    transition: transform 180ms var(--ease-out);
  }
  .open .chev {
    transform: rotate(180deg);
  }
  .n {
    color: var(--ink-3);
    font-weight: 400;
  }
  .wrap {
    display: grid;
    grid-template-rows: 0fr;
    transition: grid-template-rows 180ms var(--ease-out);
  }
  .open .wrap {
    grid-template-rows: 1fr;
  }
  /* The negative margin and padding leave room for the focus ring of the fields inside. */
  .inner {
    overflow: hidden;
    min-height: 0;
    margin: 0 -4px;
    padding: 0 4px;
  }
  .content {
    padding: var(--s-4) 0 4px;
  }
  @media (prefers-reduced-motion: reduce) {
    .wrap,
    .chev {
      transition: none;
    }
  }
</style>
